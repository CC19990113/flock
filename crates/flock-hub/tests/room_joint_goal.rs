//! T19. Exercise authenticated room → Goal creation, retries, approvals,
//! stop receipts and channel-scoped history over the real loopback router.
use flock_core::{GoalTask, GoalTaskStatus, now_unix_ms};
use flock_hub::{HubState, build_router, goal::handle_task_turn_finished};
use flock_store::FlockStore;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

struct Hub {
    state: Arc<HubState>,
    url: String,
    client: Client,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Hub {
    async fn new(store: FlockStore) -> Self {
        for room in ["R", "S"] {
            store.ensure_room(Some(room), None).unwrap();
            store
                .set_room_members(room, &["chatgpt".into(), "claude".into(), "dsh".into()])
                .unwrap();
        }
        let state =
            HubState::with_tokens(store, Some("test-peer".into()), Some("test-admin".into()));
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1", server.local_addr().unwrap());
        let router = build_router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            state,
            url,
            client,
            server,
        }
    }

    async fn post(
        &self,
        path: &str,
        body: &Value,
        peer: Option<&str>,
        expected: StatusCode,
    ) -> Value {
        let req = self.client.post(format!("{}/{path}", self.url)).json(body);
        let req = match peer {
            Some(id) => req.bearer_auth("test-peer").header("x-flock-peer", id),
            None => req.bearer_auth("test-admin"),
        };
        let response = req.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, expected, "{path} → {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn request(&self, room: &str, op: &str) -> Value {
        let body = json!({"op_id":op, "content":"Review the plan", "targets":["claude"],
            "channel_peers":["claude","chatgpt"]});
        self.post(
            &format!("rooms/{room}/human-message"),
            &body,
            None,
            StatusCode::OK,
        )
        .await
    }

    fn claim(&self) -> GoalTask {
        let mut claims = self
            .state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 8)
            .unwrap();
        assert_eq!(claims.len(), 1, "only one task may hold this workspace");
        claims.pop().unwrap().1
    }
}

fn plan(dir: &tempfile::TempDir, request: &Value) -> Value {
    json!({"request_id":request["request_id"],"title":"Review DAG","description":"Review plan",
    "workspace_path":dir.path(),"tasks":[
        {"key":"a","instruction":"Check source","assignee_peer":"claude"},
        {"key":"b","instruction":"Check tests","assignee_peer":"chatgpt"}
    ]})
}

#[tokio::test]
async fn t19_request_goal_replay_partial_retry_review_and_result_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("goal-home");
    let h = Hub::new(FlockStore::open(&db).unwrap()).await;
    let request = h.request("R", "original").await;
    let id = request["request_id"].as_str().unwrap();
    let channel = request["channel_id"].as_str().unwrap();
    assert_ne!(channel, "main");
    let mut body = plan(&dir, &request);
    let path = "rooms/R/goals";
    h.post(path, &body, Some("claude"), StatusCode::FORBIDDEN)
        .await;
    h.post("rooms/S/goals", &body, None, StatusCode::BAD_REQUEST)
        .await;
    let mut outsider = body.clone();
    outsider["tasks"][0]["assignee_peer"] = json!("dsh");
    h.post(path, &outsider, None, StatusCode::BAD_REQUEST).await;
    let (created, replay) = tokio::join!(
        h.post(path, &body, None, StatusCode::OK),
        h.post(path, &body, None, StatusCode::OK),
    );
    assert_eq!(created["goal"]["id"], replay["goal"]["id"]);
    let gid = created["goal"]["id"].as_str().unwrap();
    assert_eq!(h.state.store.list_room_messages("R", 20).unwrap().len(), 2);
    body["title"] = json!("Different payload");
    h.post(path, &body, None, StatusCode::CONFLICT).await;
    let ctl = format!("goals/{gid}/control");
    h.state.store.set_room_paused("R", true).unwrap();
    assert!(
        h.state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 2)
            .unwrap()
            .is_empty()
    );
    h.state.store.set_room_paused("R", false).unwrap();
    let first = h.claim();
    assert!(
        h.state
            .store
            .find_held_lock_by_task(&first.id)
            .unwrap()
            .is_some()
    );
    let first_path = format!("goals/{gid}/tasks/{}/report", first.id);
    let done = json!({"status":"done", "summary":"accepted first"});
    h.post(&first_path, &done, Some("dsh"), StatusCode::FORBIDDEN)
        .await;
    h.post(
        &first_path,
        &done,
        Some(&first.assignee_peer),
        StatusCode::OK,
    )
    .await;
    let second = h.claim();
    assert_ne!(first.id, second.id);
    let second_path = format!("goals/{gid}/tasks/{}/report", second.id);
    let worker = Some(second.assignee_peer.as_str());
    let failed = h
        .post(
            &second_path,
            &json!({"status":"failed","summary":"obsolete failure"}),
            worker,
            StatusCode::OK,
        )
        .await;
    assert_eq!(failed["goal"]["status"], "failed");
    h.post(
        &ctl,
        &json!({"action":"retry","task_id":second.id}),
        None,
        StatusCode::OK,
    )
    .await;
    let retry = h.claim();
    assert_eq!(retry.attempt, 2);
    assert_eq!(retry.id, second.id);
    h.post(&second_path, &done, worker, StatusCode::BAD_REQUEST)
        .await;
    handle_task_turn_finished(&h.state, &second.id, "obsolete turn").await;
    assert_eq!(
        h.state.store.get_goal_task(&retry.id).unwrap().unwrap(),
        retry
    );
    let handle = format!("{}-attempt-{}", retry.id, retry.attempt);
    handle_task_turn_finished(&h.state, &handle, "needs independent review").await;
    let approval = json!({"action":"approve","task_id":retry.id,"text":"approved replacement"});
    h.post(&ctl, &approval, worker, StatusCode::FORBIDDEN).await;
    // A fresh chat message is not a formal approval.
    let other = h.request("R", "independent").await;
    assert_ne!(other["request_id"], id);
    assert_eq!(
        h.state
            .store
            .get_goal_task(&retry.id)
            .unwrap()
            .unwrap()
            .status,
        GoalTaskStatus::NeedsReview
    );
    let final_goal = h.post(&ctl, &approval, None, StatusCode::OK).await;
    assert_eq!(final_goal["goal"]["status"], "completed");
    h.post(&second_path, &done, worker, StatusCode::BAD_REQUEST)
        .await;
    let history: Value = h
        .client
        .get(format!("{}/rooms/R/messages?channel_id={channel}", h.url))
        .bearer_auth("test-admin")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let events: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["from_peer"] == "flock-goal")
        .collect();
    assert!(events.iter().any(|m| {
        m["content"]
            .as_str()
            .unwrap()
            .starts_with("[flock-goal:failed]")
    }));
    assert!(events.iter().any(|m| {
        m["content"]
            .as_str()
            .unwrap()
            .starts_with("[flock-goal:needs_review]")
    }));
    for m in &events {
        assert_eq!(m["request_id"], id, "{m}");
        assert_eq!(m["root_request_id"], id);
        assert_eq!(m["reply_to"], id);
        assert_eq!(m["channel_id"], channel);
        let record = h
            .state
            .store
            .room_request("R", m["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        let completed = m["content"]
            .as_str()
            .unwrap()
            .starts_with("[flock-goal:completed]");
        assert_eq!(
            record.purpose.as_deref(),
            Some(if completed { "final" } else { "system" })
        );
    }
    let completions: Vec<_> = events
        .iter()
        .filter_map(|m| m["content"].as_str())
        .filter(|c| c.starts_with("[flock-goal:completed]"))
        .collect();
    assert_eq!(completions.len(), 1);
    assert!(
        completions[0].contains("approved replacement")
            && completions[0].contains("accepted first")
    );
    assert!(!completions[0].contains("obsolete failure"));
    drop(h);
    let reopened = FlockStore::open(&db).unwrap();
    let goal = reopened.get_goal_for_request("R", id).unwrap().unwrap();
    assert_eq!(goal.goal.id, gid);
    let result = reopened
        .goal_completion_message(&goal.goal)
        .unwrap()
        .unwrap();
    assert_eq!(result.content, completions[0]);
    assert_eq!(
        reopened
            .room_request("R", &result.id)
            .unwrap()
            .unwrap()
            .request_id,
        id
    );
    assert!(reopened.get_goal_for_request("S", id).unwrap().is_none());
}

#[tokio::test]
async fn t19_stop_prevents_claim_and_late_report_but_not_independent_requests() {
    let dir = tempfile::tempdir().unwrap();
    let h = Hub::new(FlockStore::open_in_memory().unwrap()).await;
    let source = h.request("R", "to-stop").await;
    let id = source["request_id"].as_str().unwrap();
    let goal = h
        .post("rooms/R/goals", &plan(&dir, &source), None, StatusCode::OK)
        .await;
    let task = h.claim();
    let stop = format!("requests/{id}/stop");
    for _ in 0..2 {
        let receipt = h.post(&stop, &json!({}), None, StatusCode::OK).await;
        assert_eq!(receipt["goal"]["goal_id"], goal["goal"]["id"]);
        assert_eq!(receipt["goal"]["stop_status"], "stopped");
    }
    assert!(
        h.state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 4)
            .unwrap()
            .is_empty()
    );
    assert!(
        h.state
            .store
            .find_held_lock_by_task(&task.id)
            .unwrap()
            .is_none()
    );
    h.post(
        &format!("goals/tasks/{}/report", task.id),
        &json!({"status":"done","summary":"late"}),
        Some(&task.assignee_peer),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let messages = h.state.store.list_room_messages("R", 20).unwrap();
    let notices: Vec<_> = messages
        .iter()
        .filter(|m| m.content.starts_with("[flock-goal:cancelled]"))
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(
        h.state
            .store
            .room_request("R", &notices[0].id)
            .unwrap()
            .unwrap()
            .request_stopped
    );
    let other = h.request("S", "independent").await;
    h.post("rooms/S/goals", &plan(&dir, &other), None, StatusCode::OK)
        .await;
    assert_ne!(h.claim().goal_id, task.goal_id);
}

#[tokio::test]
async fn t19_request_stop_interrupts_only_its_unlocked_review_verifier() {
    let h = Hub::new(FlockStore::open_in_memory().unwrap()).await;
    // Both independent tasks share an assignee and an attempt number. A review
    // verification has no running lease, and must be stopped by its task ID.
    let mut runs = Vec::new();
    for room in ["R", "S"] {
        let dir = tempfile::tempdir().unwrap();
        let req = h.request(room, room).await;
        #[cfg(windows)]
        let cmd = concat!(
            r#"powershell.exe -NoProfile -NonInteractive -Command ""#,
            "$file = [IO.File]::Open('held', 'Create', 'Write', 'None'); ",
            "Set-Content started yes; $deadline = (Get-Date).AddSeconds(12); ",
            "while (!(Test-Path release) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 50 }; ",
            r#"Set-Content finished yes; $file.Dispose()""#,
        );
        #[cfg(not(windows))]
        let cmd = "touch started; i=0; while [ ! -e release ] && [ $i -lt 240 ]; do sleep 0.05; i=$((i+1)); done; touch finished";
        let mut body = plan(&dir, &req);
        body["tasks"].as_array_mut().unwrap().truncate(1);
        body["tasks"][0]["projection"] = json!({"projection_id":room,"base_revision":"fixture"});
        body["tasks"][0]["verify_cmd"] = json!(cmd);
        h.post(&format!("rooms/{room}/goals"), &body, None, StatusCode::OK)
            .await;
        let task = h.claim();
        h.state
            .store
            .transition_attempt_and_release_lock(
                &task.id,
                Some(task.attempt),
                &[GoalTaskStatus::Running],
                GoalTaskStatus::NeedsReview,
                Some("candidate".into()),
                None,
                None,
                true,
                "needs_review",
                "manual review",
                now_unix_ms(),
            )
            .unwrap()
            .unwrap();
        assert!(
            h.state
                .store
                .find_held_lock_by_task(&task.id)
                .unwrap()
                .is_none()
        );
        let approve = h
            .client
            .post(format!("{}/goals/{}/control", h.url, task.goal_id))
            .bearer_auth("test-admin")
            .json(&json!({"action":"approve","task_id":task.id}));
        let response = tokio::spawn(async move { approve.send().await.unwrap() });
        runs.push((dir, req, task, response));
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        while !runs
            .iter()
            .all(|(dir, _, _, _)| dir.path().join("started").exists())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let receipt = h
        .post(
            &format!(
                "requests/{}/stop",
                runs[0].1["request_id"].as_str().unwrap()
            ),
            &json!({}),
            None,
            StatusCode::OK,
        )
        .await;
    // Reading the marker before allowing either script to exit tests the
    // child process itself, even if its parent shell has already exited.
    #[cfg(windows)]
    {
        assert!(std::fs::File::open(runs[0].0.path().join("held")).is_ok());
        assert_eq!(
            std::fs::File::open(runs[1].0.path().join("held"))
                .unwrap_err()
                .raw_os_error(),
            Some(32)
        );
    }
    for (dir, _, _, _) in &runs {
        std::fs::write(dir.path().join("release"), []).unwrap();
    }
    assert_eq!(receipt["goal"]["stop_status"], "stopped");
    for (index, (dir, _, task, response)) in runs.into_iter().enumerate() {
        let response = response.await.unwrap();
        let status = h
            .state
            .store
            .get_goal_task(&task.id)
            .unwrap()
            .unwrap()
            .status;
        if index == 0 {
            assert_eq!(status, GoalTaskStatus::Cancelled);
            assert!(
                !dir.path().join("finished").exists(),
                "stopped review verifier ran to completion"
            );
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(
                response
                    .text()
                    .await
                    .unwrap()
                    .contains("approval interrupted")
            );
        } else {
            assert_eq!(status, GoalTaskStatus::Done);
            assert!(dir.path().join("finished").exists());
            assert_eq!(response.status(), StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn t19_answer_waits_for_both_room_and_global_resume() {
    for (room_paused, global_paused, room_first) in [
        (true, false, false),
        (false, true, true),
        (true, true, true),
        (true, true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let h = Hub::new(FlockStore::open_in_memory().unwrap()).await;
        let req = h.request("R", "need-input").await;
        let mut body = plan(&dir, &req);
        body["tasks"].as_array_mut().unwrap().truncate(1);
        h.post("rooms/R/goals", &body, None, StatusCode::OK).await;
        let task = h.claim();
        h.post(
            &format!("goals/tasks/{}/report", task.id),
            &json!({"status":"needs_input", "question":"Which version?", "session_id":"C2"}),
            Some(&task.assignee_peer),
            StatusCode::OK,
        )
        .await;
        let store = &h.state.store;
        store.set_room_paused("R", room_paused).unwrap();
        store.set_global_paused(global_paused).unwrap();
        // Exercise the claim transaction without starting a native client even
        // if a regression allows the answer through.
        let (_, pending, claimed) = store
            .answer_needs_input_task(&task.goal_id, &task.id, "version 2", now_unix_ms())
            .unwrap();
        assert!(!claimed, "paused answer must not dispatch");
        assert_eq!(pending.status, GoalTaskStatus::Pending);
        assert_eq!(pending.attempt, task.attempt);
        assert!(store.find_held_lock_by_task(&task.id).unwrap().is_none());
        if room_first {
            store.set_room_paused("R", false).unwrap();
        } else {
            store.set_global_paused(false).unwrap();
        }
        assert!(
            store
                .claim_next_ready_tasks(now_unix_ms(), 4)
                .unwrap()
                .is_empty()
        );
        store.set_global_paused(false).unwrap();
        store.set_room_paused("R", false).unwrap();
        let resumed = h.claim();
        assert_eq!(resumed.id, task.id);
        assert_eq!(resumed.attempt, task.attempt + 1);
        assert_eq!(resumed.pending_answer.as_deref(), Some("version 2"));
        assert_eq!(resumed.worker_session_id.as_deref(), Some("C2"));
        assert!(
            store
                .claim_next_ready_tasks(now_unix_ms(), 4)
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn t19_bare_and_scoped_placeholders_bind_once_on_origin_and_worker() {
    for placeholder in ["__new__", "__new__:temporary"] {
        let dir = tempfile::tempdir().unwrap();
        let h = Hub::new(FlockStore::open_in_memory().unwrap()).await;
        let req = h.request("R", "new-session").await;
        h.post("rooms/R/goals", &plan(&dir, &req), None, StatusCode::OK)
            .await;
        let task = h.claim();
        let store = &h.state.store;
        store
            .record_attempt_binding(
                &task.id,
                Some(task.attempt),
                Some(placeholder),
                Some("dispatch"),
                None,
            )
            .unwrap()
            .unwrap();
        let saved = store
            .record_attempt_binding(&task.id, Some(task.attempt), Some("C2"), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(saved.worker_session_id.as_deref(), Some("C2"));
        assert!(
            store
                .record_attempt_binding(&task.id, Some(task.attempt), Some("C1"), None, None)
                .unwrap()
                .is_none()
        );
        let inbound = flock_core::FederationInboundTask {
            task_id: "inbound".into(),
            origin_node_id: "origin".into(),
            origin_goal_id: task.goal_id,
            origin_room_id: "R".into(),
            origin_callback_url: None,
            origin_callback_token: None,
            remote_peer_id: task.assignee_peer,
            local_room_id: "S".into(),
            worker_session_id: Some(placeholder.into()),
            workspace_path: None,
            verify_cmd: None,
            awaiting_input: false,
            created_at: now_unix_ms(),
        };
        store.upsert_federation_inbound_task(&inbound).unwrap();
        for (room, peer, sid) in [
            ("R", &inbound.remote_peer_id, "C1"),
            ("S", &inbound.remote_peer_id, "C2"),
            ("S", &inbound.remote_peer_id, "C1"),
        ] {
            store
                .bind_inbound_goal_session("inbound", room, peer, sid)
                .unwrap();
        }
        assert_eq!(
            store
                .get_federation_inbound_task("inbound")
                .unwrap()
                .unwrap()
                .worker_session_id
                .as_deref(),
            Some("C2")
        );
    }
}
