use flock_core::{
    CreateGoalRequest, GoalControlRequest, GoalStatus, GoalTaskReportRequest,
    GoalTaskStatus as Task, now_unix_ms,
};
use flock_hub::HubState;
use flock_hub::goal::{
    CallerIdentity, handle_goal_control, handle_task_report, validate_and_create_goal,
};
use flock_store::FlockStore;
use serde_json::json;
use std::sync::Arc;

fn request(dir: &tempfile::TempDir, peer: &str) -> CreateGoalRequest {
    serde_json::from_value(json!({
        "title":"S10", "description":"Review a change", "workspace_path":dir.path(),
        "tasks":[{"key":"review","instruction":"Inspect","assignee_peer":peer}]
    }))
    .unwrap()
}

fn action(name: &str, id: Option<&str>) -> GoalControlRequest {
    GoalControlRequest {
        action: name.into(),
        task_id: id.map(str::to_owned),
        from_peer: None,
        text: None,
    }
}

fn claim(state: &HubState) -> flock_core::GoalTask {
    state
        .store
        .claim_next_ready_tasks(now_unix_ms(), 1)
        .unwrap()
        .pop()
        .unwrap()
        .1
}

fn report(status: Task, summary: &str) -> GoalTaskReportRequest {
    GoalTaskReportRequest {
        status,
        summary: Some(summary.into()),
        session_id: None,
        handoff: None,
        from_peer: None,
        question: None,
    }
}

#[tokio::test]
async fn expired_review_cannot_be_retried_by_origin_or_completed_by_timeout() {
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let peer = CallerIdentity::Peer("chatgpt".into());
    let goal = validate_and_create_goal(&state, &peer, request(&dir, "chatgpt"))
        .await
        .unwrap()
        .goal;
    let task = claim(&state);
    let expired = state
        .store
        .expire_stale_leases(task.lease_expires_at.unwrap())
        .unwrap();
    let review = &expired[0].0;
    assert_eq!(review.tasks[0].status, Task::NeedsReview);
    for name in ["approve", "skip_verify", "retry"] {
        assert!(
            handle_goal_control(&state, &peer, &goal.id, action(name, Some(&task.id)))
                .await
                .is_err(),
            "{name}"
        );
    }
    assert!(
        handle_task_report(&state, &peer, &task.id, report(Task::Done, "late"))
            .await
            .is_err()
    );
    assert!(
        state
            .store
            .expire_stale_leases(i64::MAX)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        &state.store.get_goal_detail(&goal.id).unwrap().unwrap(),
        review
    );
    let done = handle_goal_control(
        &state,
        &CallerIdentity::Human,
        &goal.id,
        action("approve", Some(&task.id)),
    )
    .await
    .unwrap();
    assert_eq!(done.goal.status, GoalStatus::Completed);
    assert_eq!(done.tasks[0].approved_by.as_deref(), Some("human"));
}

#[tokio::test]
async fn findings_follow_the_accepted_attempt_independently_of_execution_status() {
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let peer = CallerIdentity::Peer("chatgpt".into());
    let goal = validate_and_create_goal(&state, &peer, request(&dir, "chatgpt"))
        .await
        .unwrap()
        .goal;
    let task = claim(&state);
    let payload = |items| json!({"version":1,"summary":"reviewed","findings":items}).to_string();
    let failed = handle_task_report(
        &state,
        &peer,
        &task.id,
        report(Task::Failed, &payload(json!([]))),
    )
    .await
    .unwrap();
    assert_eq!(failed.goal.status, GoalStatus::Failed);
    assert_eq!(failed.tasks[0].summary.as_deref(), Some("reviewed"));
    handle_goal_control(&state, &peer, &goal.id, action("retry", Some(&task.id)))
        .await
        .unwrap();
    let second = claim(&state);
    let invalid = payload(json!(["broken"]));
    assert!(
        handle_task_report(&state, &peer, &second.id, report(Task::Done, &invalid))
            .await
            .is_err()
    );
    assert_eq!(
        state.store.get_goal_task(&second.id).unwrap().unwrap(),
        second
    );
    let items = json!([{"severity":"high","message":"manual check required"}]);
    let summary = payload(items.clone());
    for _ in 0..2 {
        let done = handle_task_report(&state, &peer, &second.id, report(Task::Done, &summary))
            .await
            .unwrap();
        assert_eq!(done.goal.status, GoalStatus::Completed);
        assert_eq!(done.tasks[0].summary.as_deref(), Some("reviewed"));
        assert_eq!(done.recent_events[0].kind, "reported");
        let reports: Vec<_> = done
            .recent_events
            .iter()
            .filter(|e| e.kind == "findings")
            .map(|e| serde_json::from_str::<serde_json::Value>(&e.detail).unwrap())
            .collect();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0]["attempt"], second.attempt);
        assert_eq!(reports[0]["findings"], items);
        assert_eq!(reports[1]["attempt"], task.attempt);
        assert_eq!(reports[1]["findings"], json!([]));
    }
}

fn publish_request(state: &HubState, room: &str, id: &str) {
    let msg = flock_core::ChatMessage {
        id: id.into(),
        room_id: room.into(),
        from_peer: "human".into(),
        from_session: None,
        content: "review".into(),
        reply_to: None,
        hop_count: 0,
        attachments: vec![],
        created_at: now_unix_ms(),
        token_usage: None,
    };
    state
        .store
        .publish_room_request(
            &msg,
            Some("main"),
            None,
            "Review",
            "human",
            &[],
            None,
            &Default::default(),
        )
        .unwrap();
}

#[tokio::test]
async fn request_links_are_room_scoped_atomic_and_replay_without_new_messages() {
    use flock_hub::goal::create_room_goal_for_request;
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let room = state
        .store
        .create_room(None, &["chatgpt".into()], None, None)
        .unwrap();
    let id = &room.id;
    let create = |req_id, peer| {
        create_room_goal_for_request(
            &state,
            &CallerIdentity::Human,
            id,
            req_id,
            request(&dir, peer),
        )
    };
    assert!(create("  ", "chatgpt").await.is_err());
    assert!(create("missing", "chatgpt").await.is_err());
    publish_request(&state, id, "r1");
    publish_request(&state, id, "r2");
    assert!(create("r1", "dsh").await.is_err());
    assert!(
        state
            .store
            .get_goal_for_request(id, "r1")
            .unwrap()
            .is_none()
    );
    assert!(
        create_room_goal_for_request(
            &state,
            &CallerIdentity::Peer("chatgpt".into()),
            id,
            "r1",
            request(&dir, "chatgpt")
        )
        .await
        .is_err()
    );
    let (first, replay) = tokio::join!(create("r1", "chatgpt"), create("r1", "chatgpt"));
    let first = first.unwrap();
    assert_eq!(replay.unwrap(), first);
    assert_eq!(
        first
            .recent_events
            .iter()
            .filter(|e| e.kind == "request_linked")
            .count(),
        1
    );
    let messages = state.store.list_room_messages(id, 10).unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.reply_to.as_deref() == Some("r1"))
            .count(),
        1
    );
    assert!(create("r2", "chatgpt").await.is_err());
    let task = claim(&state);
    for i in 0..32 {
        state
            .store
            .renew_attempt_lease(
                &first.goal.id,
                &task.id,
                Some(task.attempt),
                60,
                "chatgpt",
                now_unix_ms() + i,
            )
            .unwrap();
    }
    let linked = state.store.get_goal_for_request(id, "r1").unwrap().unwrap();
    assert_eq!(linked.goal.id, first.goal.id);
    assert!(
        !linked
            .recent_events
            .iter()
            .any(|e| e.kind == "request_linked")
    );
    assert_eq!(
        state
            .store
            .get_request_for_goal(id, &first.goal.id)
            .unwrap()
            .as_deref(),
        Some("r1")
    );
    assert!(
        state
            .store
            .get_request_for_goal("other", &first.goal.id)
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .store
            .get_goal_for_request("other", "r1")
            .unwrap()
            .is_none()
    );
    state
        .store
        .cancel_goal(&first.goal.id, None, now_unix_ms())
        .unwrap();
    state.store.delete_goal(&first.goal.id).unwrap();
    assert!(
        state
            .store
            .get_goal_for_request(id, "r1")
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .store
            .get_request_for_goal(id, &first.goal.id)
            .unwrap()
            .is_none()
    );
    assert!(create("r2", "chatgpt").await.is_ok());
}

use flock_core::{FederationPushEvent, RemoteHubMode, RemoteHubRecord};
use flock_hub::goal::{
    handle_remote_task_lease_renew, handle_remote_task_report, handle_remote_task_turn_finished,
    handle_task_turn_finished, spawn_goal_worker,
};
use flock_hub::{build_router, federation::handle_federation_push_event};
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{Duration, timeout},
};

use flock_core::{HarnessKind, PeerProfile, Result};
use std::sync::atomic::{AtomicUsize, Ordering};

struct MemoryWorker {
    kind: HarnessKind,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl flock_core::HarnessRuntimeAdapter for MemoryWorker {
    fn kind(&self) -> HarnessKind {
        self.kind
    }
    fn capabilities(&self) -> flock_core::AdapterCapabilities {
        Default::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
        true
    }
    async fn list_sessions(
        &self,
        _: &PeerProfile,
        _: &flock_core::SessionFilter,
    ) -> Result<Vec<flock_core::SessionRef>> {
        Ok(vec![])
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &flock_core::AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> Result<Vec<flock_core::SessionRef>> {
        Ok(vec![])
    }
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn dispatch(
        &self,
        _: flock_core::AdapterDispatchRequest,
    ) -> Result<flock_core::AdapterDispatchOutcome> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(flock_core::AdapterDispatchOutcome {
            actual_session_id: format!("worker-{n}"),
            channel: "gui".into(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        })
    }
}

struct Pair {
    local_calls: Arc<AtomicUsize>,
    a: Arc<HubState>,
    b: Arc<HubState>,
    to_a: JoinHandle<()>,
    to_b: JoinHandle<()>,
    dir: tempfile::TempDir,
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.to_a.abort();
        self.to_b.abort();
    }
}

impl Pair {
    async fn new() -> Self {
        let hub = |calls: Arc<AtomicUsize>| {
            let mut state = HubState::with_tokens(
                FlockStore::open_in_memory().unwrap(),
                Some(flock_core::generate_federation_token()),
                Some(flock_core::generate_federation_token()),
            );
            let kind = state
                .store
                .resolve_peer("chatgpt")
                .unwrap()
                .unwrap()
                .harness_kind;
            let adapters = &mut Arc::get_mut(&mut state).unwrap().runtime_adapters;
            adapters.clear();
            adapters.insert(kind, Arc::new(MemoryWorker { kind, calls }));
            state
        };
        let local_calls = Arc::new(AtomicUsize::new(0));
        let (a, b) = (hub(local_calls.clone()), hub(Arc::new(AtomicUsize::new(0))));
        let to_b = connect(&a, &b).await;
        let to_a = connect(&b, &a).await;
        Self {
            local_calls,
            a,
            b,
            to_a,
            to_b,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    async fn create(&self) -> flock_core::GoalTask {
        validate_and_create_goal(
            &self.a,
            &CallerIdentity::Human,
            request(&self.dir, "other:chatgpt"),
        )
        .await
        .unwrap()
        .tasks
        .remove(0)
    }

    async fn wait_for_inbound(&self, id: &str, handle: &str) {
        timeout(Duration::from_secs(5), async {
            loop {
                let t = self.a.store.get_goal_task(id).unwrap().unwrap();
                assert!(
                    !matches!(t.status, Task::Failed | Task::NeedsReview),
                    "dispatch failed: {:?}",
                    t.summary
                );
                if let Some(inbound) = self.b.store.get_federation_inbound_task(handle).unwrap()
                    && inbound.worker_session_id.is_some()
                    && self
                        .a
                        .store
                        .get_federation_goal_link(handle)
                        .unwrap()
                        .is_some()
                {
                    assert_eq!(inbound.origin_goal_id, t.goal_id);
                    assert_eq!(inbound.remote_peer_id, "chatgpt");
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("no inbound record or return link on loopback");
    }

    async fn from_worker(&self, handle: &str, status: Task, summary: &str) {
        handle_task_report(
            &self.b,
            &CallerIdentity::Peer("chatgpt".into()),
            handle,
            report(status, summary),
        )
        .await
        .unwrap();
    }
}

async fn connect(local: &Arc<HubState>, remote: &Arc<HubState>) -> JoinHandle<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let token = flock_core::generate_federation_token();
    remote
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            enabled: Some(true),
            discoverable: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    remote
        .federation
        .add_paired_inbound_token(
            "paired".into(),
            token.clone(),
            Some(local.federation.config_snapshot().await.node_id),
        )
        .await
        .unwrap();
    let router = build_router(remote.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let hub = RemoteHubRecord {
        id: "other".into(),
        remote_node_id: Some(remote.federation.config_snapshot().await.node_id),
        display_name: "Other".into(),
        os: None,
        url,
        fallback_urls: vec![],
        auth_token: token,
        peer_prefix: "other".into(),
        mode: RemoteHubMode::Paired,
        enabled: true,
        auto_sync_peers: false,
        exposed_remote_peers: None,
        last_seen_at: None,
        last_error: None,
        created_at: 1,
        updated_at: 1,
    };
    local.store.upsert_remote_hub(&hub).unwrap();
    let mut peers = flock_hub::federation::build_local_peer_descriptors(remote).await;
    peers.retain(|p| p.id == "chatgpt");
    for peer in &mut peers {
        peer.online = true;
    }
    local
        .federation
        .sync_remote_peers_to_store(local, &hub, &peers)
        .await;
    handle_federation_push_event(
        local,
        Some(&hub.id),
        None,
        None,
        FederationPushEvent::PeersSnapshot {
            node_id: hub.remote_node_id.clone().unwrap(),
            peers,
        },
    )
    .await
    .unwrap();
    server
}

#[tokio::test]
async fn dual_hub_retry_accepts_only_current_dispatch_and_preserves_review_gate() {
    let p = Pair::new().await;
    let task = p.create().await;
    let id = &task.id;
    // A separate peer-created goal on the same hub must not dispatch until human approval.
    let mut pending = request(&p.dir, "other:chatgpt");
    pending.tasks[0].verify_cmd = Some("echo review".into());
    let origin = CallerIdentity::Peer("chatgpt".into());
    let blocked = validate_and_create_goal(&p.a, &origin, pending)
        .await
        .unwrap();
    assert_eq!(blocked.goal.status, GoalStatus::PendingApproval);
    spawn_goal_worker(p.a.clone());
    p.wait_for_inbound(id, id).await;
    p.from_worker(id, Task::Failed, "retry me").await;
    assert_eq!(
        p.a.store.get_goal_task(id).unwrap().unwrap().status,
        Task::Failed
    );
    handle_goal_control(
        &p.a,
        &CallerIdentity::Human,
        &task.goal_id,
        action("retry", Some(id)),
    )
    .await
    .unwrap();
    let current = format!("{id}-attempt-2");
    p.wait_for_inbound(id, &current).await;
    let before = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert_eq!(before.tasks[0].attempt, 2);
    assert_eq!(
        before.tasks[0].delivery_id.as_deref(),
        Some(current.as_str())
    );
    for session in [None, Some("old")] {
        handle_remote_task_report(
            &p.a,
            id,
            Task::Done,
            Some("late".into()),
            None,
            None,
            session.map(str::to_owned),
        )
        .await
        .unwrap();
        handle_remote_task_turn_finished(&p.a, id, session, None, Some("late")).await;
    }
    handle_remote_task_lease_renew(&p.a, id, Some(7200))
        .await
        .unwrap();
    let worker = CallerIdentity::Peer("other:chatgpt".into());
    assert!(
        handle_goal_control(
            &p.a,
            &worker,
            &task.goal_id,
            action("renew_lease", Some(id))
        )
        .await
        .is_err()
    );
    assert!(
        handle_task_report(&p.a, &worker, id, report(Task::Done, "late"))
            .await
            .is_err()
    );
    handle_task_turn_finished(&p.a, id, "late").await;
    assert_eq!(
        p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap(),
        before
    );
    assert!(p.a.store.find_held_lock_by_task(id).unwrap().is_some());
    let summary =
        json!({"version":1,"summary":"inspected","findings":[{"message":"check output"}]})
            .to_string();
    p.from_worker(&current, Task::Done, &summary).await;
    let done = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert_eq!(done.goal.status, GoalStatus::Completed);
    assert_eq!(done.tasks[0].summary.as_deref(), Some("inspected"));
    assert_eq!(
        done.recent_events
            .iter()
            .filter(|e| e.kind == "findings")
            .count(),
        1
    );
    for name in ["approve", "skip_verify"] {
        let mut req = action(name, None);
        req.from_peer = Some("human".into());
        assert!(
            handle_goal_control(&p.a, &origin, &blocked.goal.id, req)
                .await
                .is_err()
        );
    }
    assert_eq!(
        p.a.store
            .get_goal_detail(&blocked.goal.id)
            .unwrap()
            .unwrap(),
        blocked
    );
    assert!(
        p.b.store
            .get_federation_inbound_task(&blocked.tasks[0].id)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn t19_remote_request_checks_callback_route_and_keeps_unconfirmed_exit_visible() {
    let p = Pair::new().await;
    let room =
        p.a.store
            .create_room(None, &["other:chatgpt".into()], None, None)
            .unwrap();
    publish_request(&p.a, &room.id, "remote-request");
    let detail = flock_hub::goal::create_room_goal_for_request(
        &p.a,
        &CallerIdentity::Human,
        &room.id,
        "remote-request",
        request(&p.dir, "other:chatgpt"),
    )
    .await
    .unwrap();
    let task = &detail.tasks[0];
    spawn_goal_worker(p.a.clone());
    p.wait_for_inbound(&task.id, &task.id).await;
    let before = p.a.store.get_goal_task(&task.id).unwrap().unwrap();
    for (hub, node, peer) in [
        (None, None, "chatgpt"),
        (Some("wrong"), None, "chatgpt"),
        (Some("other"), Some("wrong"), "chatgpt"),
        (Some("other"), None, "dsh"),
    ] {
        let result = handle_federation_push_event(
            &p.a,
            hub,
            node,
            None,
            FederationPushEvent::GoalTaskReport {
                task_id: task.id.clone(),
                status: Task::Done,
                summary: Some("wrong".into()),
                question: None,
                verify_output: None,
                session_id: None,
                from_peer: Some(peer.into()),
            },
        )
        .await;
        assert!(matches!(
            result,
            Err(flock_core::FlockError::PermissionDenied(_))
        ));
    }
    assert!(
        handle_task_report(
            &p.a,
            &CallerIdentity::Peer("other:chatgpt".into()),
            &task.id,
            report(Task::Done, "wrong")
        )
        .await
        .is_err()
    );
    assert_eq!(before, p.a.store.get_goal_task(&task.id).unwrap().unwrap());
    handle_federation_push_event(
        &p.a,
        Some("other"),
        None,
        None,
        FederationPushEvent::GoalTaskLeaseRenew {
            task_id: task.id.clone(),
            extend_secs: Some(7200),
        },
    )
    .await
    .unwrap();
    assert!(
        p.a.store
            .get_goal_task(&task.id)
            .unwrap()
            .unwrap()
            .lease_expires_at
            > before.lease_expires_at
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app =
        build_router(p.a.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let response = reqwest::Client::new()
        .post(format!(
            "http://{address}/api/v1/requests/remote-request/stop"
        ))
        .bearer_auth(p.a.admin_token.as_deref().unwrap())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let reply: serde_json::Value = response.json().await.unwrap();
    let repeated: serde_json::Value = reqwest::Client::new()
        .post(format!("http://{address}/api/v1/requests/remote-request/stop"))
        .bearer_auth(p.a.admin_token.as_deref().unwrap())
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    server.abort();
    assert_eq!(reply["goal"], repeated["goal"]);
    let refreshed = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert_eq!(refreshed.recent_events.iter().filter(|e| e.kind == "shutdown_pending").count(), 1);
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    assert_eq!(reply["goal"]["stop_status"], "unconfirmed");
    assert_eq!(reply["goal"]["unconfirmed_tasks"], json!([task.id]));
    assert!(
        p.a.store
            .find_held_lock_by_task(&task.id)
            .unwrap()
            .is_some()
    );
    let messages = p.a.store.list_room_messages(&room.id, 30).unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m.reply_to.as_deref() == Some("remote-request")
                && m.content.contains("Worker exit unconfirmed"))
    );
    handle_remote_task_report(
        &p.a,
        &task.id,
        Task::Done,
        Some("late".into()),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        p.a.store.get_goal_task(&task.id).unwrap().unwrap().status,
        Task::Cancelled
    );
}

#[tokio::test]
async fn cancel_ack_is_not_worker_exit() {
    let p = Pair::new().await;
    let task = p.create().await;
    spawn_goal_worker(p.a.clone());
    p.wait_for_inbound(&task.id, &task.id).await;
    for _ in 0..2 {
        let error = handle_goal_control(
            &p.a,
            &CallerIdentity::Human,
            &task.goal_id,
            action("cancel", None),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("shutdown not confirmed"),
            "{error}"
        );
        assert!(
            p.a.store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_some()
        );
    }
    let detail = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert!(
        detail
            .recent_events
            .iter()
            .any(|ev| ev.kind == "shutdown_pending" && ev.detail.contains("cancel accepted"))
    );
    p.a.store
        .reconcile_running_tasks_on_boot(now_unix_ms())
        .unwrap();
    assert!(
        p.a.store
            .find_held_lock_by_task(&task.id)
            .unwrap()
            .is_some()
    );
    let stopped = &detail.tasks[0];
    p.a.store
        .release_unconfirmed_task_lock(stopped, stopped.updated_at + 60_000)
        .unwrap();
    let recovered = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert!(
        recovered
            .recent_events
            .iter()
            .any(|ev| ev.kind == "shutdown_unconfirmed")
    );
    assert!(
        p.a.store
            .find_held_lock_by_task(&task.id)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn disconnected_remote_has_no_receipt_and_never_falls_back_to_local() {
    let mut p = Pair::new().await;
    let task = p.create().await;
    p.to_b.abort();
    let _ = (&mut p.to_b).await;
    spawn_goal_worker(p.a.clone());
    let failed = timeout(Duration::from_secs(10), async {
        loop {
            let t = p.a.store.get_goal_task(&task.id).unwrap().unwrap();
            if !matches!(t.status, Task::Pending | Task::Running) {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(p.local_calls.load(Ordering::SeqCst), 0);
    assert_eq!(failed.status, Task::Failed);
    assert_eq!(failed.assignee_peer, "other:chatgpt");
    assert!(failed.worker_session_id.is_none());
    assert!(
        p.a.store
            .get_federation_goal_link(&task.id)
            .unwrap()
            .is_none()
    );
    assert!(
        p.b.store
            .get_federation_inbound_task(&task.id)
            .unwrap()
            .is_none()
    );
    let detail = p.a.store.get_goal_detail(&task.goal_id).unwrap().unwrap();
    assert!(
        !detail
            .recent_events
            .iter()
            .any(|e| e.kind.eq_ignore_ascii_case("delivered"))
    );
    assert!(failed.summary.unwrap().contains("unconfirmed"));
}

#[tokio::test]
async fn replacing_remote_registration_with_local_peer_cannot_redirect_work() {
    let p = Pair::new().await;
    let task = p.create().await;
    let mut replacement = p.a.store.resolve_peer("chatgpt").unwrap().unwrap();
    replacement.id = task.assignee_peer.clone();
    replacement.aliases.clear();
    p.a.store.upsert_peer(&replacement).unwrap();
    assert!(matches!(
        p.a.store
            .resolve_peer(&task.assignee_peer)
            .unwrap()
            .unwrap()
            .endpoint,
        flock_core::PeerEndpoint::Local
    ));
    spawn_goal_worker(p.a.clone());
    timeout(Duration::from_secs(5), async {
        loop {
            let t = p.a.store.get_goal_task(&task.id).unwrap().unwrap();
            assert_eq!(p.local_calls.load(Ordering::SeqCst), 0);
            if t.status == Task::Failed {
                assert!(t.summary.unwrap().contains("unconfirmed"));
                assert!(t.delivery_id.is_none());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}
