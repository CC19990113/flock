use flock_core::{
    now_unix_ms, CreateGoalRequest, FlockError, GoalCallbackMode, GoalControlRequest, GoalStatus,
    GoalTaskInput, GoalTaskReportRequest, GoalTaskStatus,
};
use flock_hub::goal::{
    handle_goal_control, handle_task_report, handle_task_turn_finished, run_verify_cmd,
    validate_and_create_goal,
};
use flock_hub::{build_router, HubState};
use flock_store::FlockStore;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

fn make_state() -> (Arc<HubState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    let state = HubState::new(store);
    (state, dir)
}

fn task_in(
    key: &str,
    peer: &str,
    deps: Vec<&str>,
    lock_key: Option<&str>,
    verify_cmd: Option<&str>,
) -> GoalTaskInput {
    GoalTaskInput {
        key: key.to_string(),
        title: format!("Task {key}"),
        instruction: format!("Execute {key}"),
        assignee_peer: peer.to_string(),
        blocked_by: deps.into_iter().map(str::to_string).collect(),
        lock_key: lock_key.map(str::to_string),
        verify_cmd: verify_cmd.map(str::to_string),
    }
}

async fn start_http_hub(state: Arc<HubState>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

async fn parse_mcp_json_or_sse(resp: reqwest::Response) -> Value {
    let body = resp.text().await.unwrap();
    if let Ok(v) = serde_json::from_str::<Value>(&body) {
        return v;
    }
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data:")
            && let Ok(v) = serde_json::from_str::<Value>(data.trim())
        {
            return v;
        }
    }
    panic!("unexpected MCP response body: {body}");
}

#[tokio::test]
async fn dag_validation_rejects_cycles_self_loops_missing_deps_and_duplicates() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    // Empty tasks
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Empty".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Duplicate key
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Dup".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![
                task_in("a", "claude", vec![], None, None),
                task_in("a", "chatgpt", vec![], None, None),
            ],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Self-loop
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Self".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("a", "claude", vec!["a"], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Unknown blocked_by
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "MissingDep".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("a", "claude", vec!["ghost"], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Cycle a -> b -> a
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Cycle".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![
                task_in("a", "claude", vec!["b"], None, None),
                task_in("b", "chatgpt", vec!["a"], None, None),
            ],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Invalid workspace
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "BadWs".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: "/nonexistent/flock/goal/dir/12345".into(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("a", "claude", vec![], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Unknown assignee
    let err = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "BadPeer".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("a", "nonexistent_peer", vec![], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::NotFound(_)));
}

#[tokio::test]
async fn verify_cmd_rce_gate_and_lock_free_execution() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    // Peer (non-human) creating goal with verify_cmd -> PendingApproval
    let detail = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Verify Gate".into(),
            description: "Test RCE gate".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: Some("cc".into()),
            from_session: Some("cc-sess-1".into()),
            callback_mode: Some(GoalCallbackMode::Inject), // push_cli must coerce to Notify!
            lease_timeout_secs: None,
            tasks: vec![
                task_in("pass_task", "chatgpt", vec![], None, Some("echo verified_ok")),
                task_in("fail_task", "grok", vec!["pass_task"], None, Some("echo fail_msg >&2 && exit 1")),
            ],
        },
    )
    .await
    .unwrap();

    assert_eq!(detail.goal.status, GoalStatus::PendingApproval);
    assert_eq!(detail.goal.origin_peer, "claude");
    assert_eq!(detail.goal.callback_mode, GoalCallbackMode::Notify);

    // Nothing claims while pending_approval
    assert!(state
        .store
        .claim_next_ready_tasks(now_unix_ms(), 4)
        .unwrap()
        .is_empty());

    // Human approves goal -> Active
    let approved = handle_goal_control(
        &state,
        "human",
        &detail.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: None,
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(approved.goal.status, GoalStatus::Active);

    // Claim pass_task and report done -> verify_cmd passes -> Done
    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].1.key, "pass_task");

    let after_pass = handle_task_report(
        &state,
        "chatgpt",
        &claimed[0].1.id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::Done,
            summary: Some("Implemented".into()),
            question: None,
            session_id: Some("cg-1".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(after_pass.tasks[0].status, GoalTaskStatus::Done);
    assert!(after_pass.tasks[0]
        .verify_output
        .as_deref()
        .unwrap()
        .contains("verified_ok"));

    // Claim fail_task and report done -> verify_cmd fails -> NeedsReview
    let claimed2 = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed2.len(), 1);
    assert_eq!(claimed2[0].1.key, "fail_task");

    let after_fail = handle_task_report(
        &state,
        "grok",
        &claimed2[0].1.id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::Done,
            summary: Some("Done".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(after_fail.goal.status, GoalStatus::NeedsAttention);
    assert_eq!(after_fail.tasks[1].status, GoalTaskStatus::NeedsReview);
    assert!(after_fail.tasks[1]
        .verify_output
        .as_deref()
        .unwrap()
        .contains("fail_msg"));

    // Direct run_verify_cmd timeout test (clamped min 5s)
    let timed_out = run_verify_cmd(&ws, "sleep 7", 5).await;
    assert!(!timed_out.passed);
    assert!(timed_out.timed_out);
}

#[tokio::test]
async fn forget_to_report_fallback_and_authorization_guards() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let detail = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Fallback & Auth".into(),
            description: "Check fallback and perms".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![
                task_in("t1", "chatgpt", vec![], None, None),
                task_in("t2", "dsh", vec!["t1"], None, None),
            ],
        },
    )
    .await
    .unwrap();
    assert_eq!(detail.goal.status, GoalStatus::Active);

    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed.len(), 1);
    let t1_id = claimed[0].1.id.clone();

    // Non-assignee cannot report
    let err = handle_task_report(
        &state,
        "grok",
        &t1_id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::Done,
            summary: Some("hijack".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::PermissionDenied(_)));

    // Worker cannot control goal
    let err = handle_goal_control(
        &state,
        "chatgpt",
        &detail.goal.id,
        GoalControlRequest {
            action: "pause".into(),
            task_id: None,
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::PermissionDenied(_)));

    // Worker exits turn without calling flock_goal(report) -> NeedsReview (never auto-done!)
    handle_task_turn_finished(&state, &t1_id, "Final trailing output from chatgpt").await;
    let mid = state.store.get_goal_detail(&detail.goal.id).unwrap().unwrap();
    assert_eq!(mid.goal.status, GoalStatus::NeedsAttention);
    assert_eq!(mid.tasks[0].status, GoalTaskStatus::NeedsReview);
    // Downstream t2 remains blocked!
    assert!(state
        .store
        .claim_next_ready_tasks(now_unix_ms(), 4)
        .unwrap()
        .is_empty());

    // Origin approves t1 -> Done -> unlocks t2
    handle_goal_control(
        &state,
        "claude",
        &detail.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: Some(t1_id),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let claimed2 = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed2.len(), 1);
    assert_eq!(claimed2[0].1.key, "t2");

    // Cancel goal -> rejects late report
    handle_goal_control(
        &state,
        "claude",
        &detail.goal.id,
        GoalControlRequest {
            action: "cancel".into(),
            task_id: None,
            text: Some("stop".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let late_err = handle_task_report(
        &state,
        "dsh",
        &claimed2[0].1.id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::Done,
            summary: Some("late".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(late_err, FlockError::InvalidRequest(_)));
}

#[tokio::test]
async fn mcp_tools_list_exposes_flock_goal() {
    let (state, _dir) = make_state();
    let addr = start_http_hub(state).await;
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");

    let init_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "goal-test", "version": "0.2.5" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init_resp.status().is_success());
    let mcp_session = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let notif_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert!(notif_resp.status().is_success());

    let list_http_resp = http
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_session)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    let list_resp = parse_mcp_json_or_sse(list_http_resp).await;
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 11);
    assert!(
        tools.iter().any(|t| t["name"] == "flock_goal"),
        "flock_goal must be exposed in MCP tools/list"
    );
}

#[tokio::test]
async fn skip_verify_strips_commands_and_completes_tasks_without_running_verify_cmd() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let created = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "Skip Verify Test".into(),
            description: "Reject verify_cmd but run task".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("claude".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, Some("false"))],
        },
    )
    .await
    .unwrap();
    assert_eq!(created.goal.status, GoalStatus::PendingApproval);
    assert_eq!(created.tasks[0].verify_cmd.as_deref(), Some("false"));

    let addr = start_http_hub(state.clone()).await;
    let http = reqwest::Client::new();
    let ctrl_resp = http
        .post(format!("http://{addr}/api/v1/goals/{}/control", created.goal.id))
        .json(&json!({
            "action": "skip_verify",
            "from_peer": "human"
        }))
        .send()
        .await
        .unwrap();
    assert!(ctrl_resp.status().is_success());
    let skipped: flock_core::GoalDetail = ctrl_resp.json().await.unwrap();
    assert_eq!(skipped.goal.status, GoalStatus::Active);
    assert_eq!(skipped.tasks[0].verify_cmd, None);

    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].1.verify_cmd, None);

    let reported = handle_task_report(
        &state,
        "chatgpt",
        &claimed[0].1.id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::Done,
            summary: Some("Task finished cleanly without verify_cmd".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(reported.goal.status, GoalStatus::Completed);
    assert_eq!(reported.tasks[0].status, GoalTaskStatus::Done);
    assert_eq!(reported.tasks[0].verify_output, None);
}

#[tokio::test]
async fn pending_approval_blocks_origin_peer_self_approve_and_delete_works() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let created = validate_and_create_goal(
        &state,
        "claude",
        CreateGoalRequest {
            title: "RCE Anti-Spoof".into(),
            description: "Origin peer must not approve own verify_cmd".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("claude".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, Some("echo test"))],
        },
    )
    .await
    .unwrap();
    assert_eq!(created.goal.status, GoalStatus::PendingApproval);

    // Peer caller cannot approve own verify_cmd, even if spoofing from_peer: "human" in body!
    let spoof_err = handle_goal_control(
        &state,
        "claude",
        &created.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: None,
            text: None,
            from_peer: Some("human".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(spoof_err, FlockError::PermissionDenied(_)));

    let addr = start_http_hub(state.clone()).await;
    let http = reqwest::Client::new();

    // HTTP peer caller spoofing from_peer="human" also blocked (403)
    let http_spoof = http
        .post(format!("http://{addr}/api/v1/goals/{}/control", created.goal.id))
        .header("x-flock-peer", "claude")
        .json(&json!({
            "action": "approve",
            "from_peer": "human"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(http_spoof.status(), reqwest::StatusCode::FORBIDDEN);

    // Deleting non-terminal goal fails with 400
    let del_active = http
        .delete(format!("http://{addr}/api/v1/goals/{}", created.goal.id))
        .send()
        .await
        .unwrap();
    assert_eq!(del_active.status(), reqwest::StatusCode::BAD_REQUEST);

    // Cancel then delete succeeds
    let cancel_resp = http
        .post(format!("http://{addr}/api/v1/goals/{}/control", created.goal.id))
        .json(&json!({ "action": "cancel", "from_peer": "human" }))
        .send()
        .await
        .unwrap();
    assert!(cancel_resp.status().is_success());

    let del_resp = http
        .delete(format!("http://{addr}/api/v1/goals/{}", created.goal.id))
        .send()
        .await
        .unwrap();
    assert!(del_resp.status().is_success());

    let list_resp: Vec<flock_core::GoalDetail> = http
        .get(format!("http://{addr}/api/v1/goals"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list_resp.iter().all(|g| g.goal.id != created.goal.id));
}

#[tokio::test]
async fn fast_answer_waits_for_inflight_dispatch_session_binding() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let created = validate_and_create_goal(
        &state,
        "human",
        CreateGoalRequest {
            title: "Inflight Answer Sync".into(),
            description: "Ensure answer waits for inflight watch channel".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    let task_id = claimed[0].1.id.clone();

    let (tx, rx) = tokio::sync::watch::channel(false);
    {
        let mut map = state.inflight_goal_tasks.lock().unwrap();
        map.insert(task_id.clone(), rx);
    }

    // Worker reports needs_input mid-turn
    handle_task_report(
        &state,
        "chatgpt",
        &task_id,
        GoalTaskReportRequest {
            status: GoalTaskStatus::NeedsInput,
            summary: None,
            question: Some("Continue?".into()),
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();

    // Pause answering in background while simulated CLI finishes & persists worker_session_id
    let st_bg = state.clone();
    let tid_bg = task_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        st_bg
            .store
            .record_task_dispatch_binding(&tid_bg, Some("sess-inflight-1"), None, None)
            .unwrap();
        {
            let mut map = st_bg.inflight_goal_tasks.lock().unwrap();
            map.remove(&tid_bg);
        }
        let _ = tx.send(true);
    });

    let answered = handle_goal_control(
        &state,
        "human",
        &created.goal.id,
        GoalControlRequest {
            action: "answer".into(),
            task_id: Some(task_id),
            text: Some("yes".into()),
            from_peer: Some("human".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        answered.tasks[0].worker_session_id.as_deref(),
        Some("sess-inflight-1")
    );
}
