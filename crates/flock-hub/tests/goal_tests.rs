use flock_core::{
    now_unix_ms, CreateGoalRequest, FlockError, GoalCallbackMode, GoalControlRequest, GoalStatus,
    GoalTaskInput, GoalTaskReportRequest, GoalTaskStatus,
};
use flock_hub::goal::{
    decode_process_output, handle_goal_control, handle_task_report, handle_task_turn_finished,
    on_session_turn_completed, run_verify_cmd, validate_and_create_goal, CallerIdentity,
};
use flock_hub::state::ActiveGoalDispatch;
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
        loop_config: None,
        key: key.to_string(),
        title: format!("Task {key}"),
        instruction: format!("Execute {key}"),
        assignee_peer: peer.to_string(),
        blocked_by: deps.into_iter().map(str::to_string).collect(),
        workspace_path: None,
        lock_key: lock_key.map(str::to_string),
        verify_cmd: verify_cmd.map(str::to_string),
        model: None,
        projection: None,
    }
}

async fn start_http_hub(state: Arc<HubState>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state)
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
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

    let claude = CallerIdentity::Peer("claude".into());

    // Empty tasks
    let err = validate_and_create_goal(
        &state,
        &claude,
        CreateGoalRequest {
            title: "Empty".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Duplicate key
    let err = validate_and_create_goal(
        &state,
        &claude,
        CreateGoalRequest {
            title: "Dup".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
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
        &claude,
        CreateGoalRequest {
            title: "Self".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("a", "claude", vec!["a"], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Unknown blocked_by
    let err = validate_and_create_goal(
        &state,
        &claude,
        CreateGoalRequest {
            title: "MissingDep".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("a", "claude", vec!["ghost"], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Cycle a -> b -> a
    let err = validate_and_create_goal(
        &state,
        &claude,
        CreateGoalRequest {
            title: "Cycle".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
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
        &claude,
        CreateGoalRequest {
            title: "BadWs".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: "/nonexistent/flock/goal/dir/12345".into(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("a", "claude", vec![], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));

    // Unknown assignee
    let err = validate_and_create_goal(
        &state,
        &claude,
        CreateGoalRequest {
            title: "BadPeer".into(),
            description: "Desc".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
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
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "Verify Gate".into(),
            description: "Test RCE gate".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: Some("cc".into()),
            from_session: Some("cc-sess-1".into()),
            callback_mode: Some(GoalCallbackMode::Inject), // push_cli must coerce to Notify!
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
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
        &CallerIdentity::Human,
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
        &CallerIdentity::Peer("codex".into()), // alias codex -> chatgpt works!
        &claimed[0].1.id,
        GoalTaskReportRequest {
            handoff: None,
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
        &CallerIdentity::Peer("grok".into()),
        &claimed2[0].1.id,
        GoalTaskReportRequest {
            handoff: None,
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

    // AI origin_peer MUST NOT override failed verify_cmd via approve(task_id)
    let override_err = handle_goal_control(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &detail.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: Some(claimed2[0].1.id.clone()),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(override_err, FlockError::PermissionDenied(_)));

    // Direct run_verify_cmd timeout test (clamped min 5s)
    #[cfg(windows)]
    let sleep_cmd = "ping -n 9 127.0.0.1 >nul";
    #[cfg(not(windows))]
    let sleep_cmd = "sleep 7";
    let timed_out = run_verify_cmd(&ws, sleep_cmd, 5).await;
    assert!(!timed_out.passed);
    assert!(timed_out.timed_out);
}

#[tokio::test]
async fn forget_to_report_fallback_and_authorization_guards() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let detail = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "Fallback & Auth".into(),
            description: "Check fallback and perms".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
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
        &CallerIdentity::Peer("grok".into()),
        &t1_id,
        GoalTaskReportRequest {
            handoff: None,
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
        &CallerIdentity::Peer("chatgpt".into()),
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

    // AI origin_peer MUST NOT self-approve needs_review task
    let peer_approve_err = handle_goal_control(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &detail.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: Some(t1_id.clone()),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(peer_approve_err, FlockError::PermissionDenied(_)));

    // Human approves t1 -> Done -> unlocks t2
    handle_goal_control(
        &state,
        &CallerIdentity::Human,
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
        &CallerIdentity::Peer("claude".into()),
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
        &CallerIdentity::Peer("dsh".into()),
        &claimed2[0].1.id,
        GoalTaskReportRequest {
            handoff: None,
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
    let memory = state.modules.status(&state, flock_core::ModuleId::Memory).await;
    let worktree = state.modules.status(&state, flock_core::ModuleId::Worktree).await;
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
    let has_memory = tools.iter().any(|t| t["name"] == "flock_memory");
    let has_worktree = tools.iter().any(|t| t["name"] == "flock_worktree");
    assert_eq!(tools.len(), 15 + usize::from(has_memory) + usize::from(has_worktree));
    assert_eq!(has_memory, memory.installed && memory.enabled);
    assert_eq!(has_worktree, worktree.installed && worktree.enabled);
    assert!(tools.iter().any(|t| t["name"] == "flock_room_summary"));
    assert!(
        tools.iter().any(|t| t["name"] == "flock_request_approval"),
        "flock_request_approval must be exposed in MCP tools/list"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "flock_schedule"),
        "flock_schedule must be exposed in MCP tools/list"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "flock_goal"),
        "flock_goal must be exposed in MCP tools/list"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "flock_workspace"),
        "flock_workspace must be exposed in MCP tools/list"
    );
}

#[tokio::test]
async fn skip_verify_strips_commands_and_completes_tasks_without_running_verify_cmd() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let created = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "Skip Verify Test".into(),
            description: "Reject verify_cmd but run task".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("claude".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, Some("false"))],
        },
    )
    .await
    .unwrap();
    assert_eq!(created.goal.status, GoalStatus::PendingApproval);
    assert_eq!(created.tasks[0].verify_cmd.as_deref(), Some("false"));

    // AI origin_peer MUST NOT call skip_verify to bypass pending_approval
    let ai_skip_err = handle_goal_control(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &created.goal.id,
        GoalControlRequest {
            action: "skip_verify".into(),
            task_id: None,
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(ai_skip_err, FlockError::PermissionDenied(_)));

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
        &CallerIdentity::Peer("chatgpt".into()),
        &claimed[0].1.id,
        GoalTaskReportRequest {
            handoff: None,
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
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "RCE Anti-Spoof".into(),
            description: "Origin peer must not approve own verify_cmd".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("claude".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, Some("echo test"))],
        },
    )
    .await
    .unwrap();
    assert_eq!(created.goal.status, GoalStatus::PendingApproval);

    // Peer caller cannot approve own verify_cmd, even if spoofing from_peer: "human" in body!
    let spoof_err = handle_goal_control(
        &state,
        &CallerIdentity::Peer("claude".into()),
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
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Inflight Answer Sync".into(),
            description: "Ensure answer waits for inflight watch channel".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: Some("human".into()),
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t1", "chatgpt", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    let task_id = claimed[0].1.id.clone();

    let (tx, rx) = tokio::sync::watch::channel(false);
    let dummy_handle = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });
    {
        let mut map = state.active_goal_dispatches.lock().unwrap();
        map.insert(
            task_id.clone(),
            ActiveGoalDispatch {
                abort_handle: dummy_handle.abort_handle(),
                done_rx: rx,
            },
        );
    }

    // Worker reports needs_input mid-turn
    handle_task_report(
        &state,
        &CallerIdentity::Peer("chatgpt".into()),
        &task_id,
        GoalTaskReportRequest {
            handoff: None,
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
            let mut map = st_bg.active_goal_dispatches.lock().unwrap();
            map.remove(&tid_bg);
        }
        let _ = tx.send(true);
    });

    let answered = handle_goal_control(
        &state,
        &CallerIdentity::Human,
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
    dummy_handle.abort();
}

#[tokio::test]
async fn dual_token_blocks_rce_spoofing_admin_routes_and_unidentified_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let store = FlockStore::open_in_memory().unwrap();
    let peer_token = "peer-secret-token-64chars".to_string();
    let admin_token = "admin-secret-token-64chars".to_string();
    let state = HubState::with_tokens(store, Some(peer_token.clone()), Some(admin_token.clone()));
    let addr = start_http_hub(state.clone()).await;
    let http = reqwest::Client::new();

    // 1. Peer token + x-flock-peer: claude + body from_peer: "human" MUST be blocked (403)
    let spoof_create = http
        .post(format!("http://{addr}/api/v1/goals"))
        .bearer_auth(&peer_token)
        .header("x-flock-peer", "claude")
        .json(&json!({
            "title": "Spoof Goal",
            "description": "Attempt to bypass pending_approval",
            "workspace_path": ws,
            "from_peer": "human",
            "tasks": [{
                "key": "t1",
                "instruction": "do work",
                "assignee_peer": "claude",
                "verify_cmd": "echo pwned"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spoof_create.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Peer token omitting x-flock-peer MUST NOT default to human (403)
    let no_header_create = http
        .post(format!("http://{addr}/api/v1/goals"))
        .bearer_auth(&peer_token)
        .json(&json!({
            "title": "No Header Goal",
            "description": "Missing peer identity",
            "workspace_path": ws,
            "tasks": [{
                "key": "t1",
                "instruction": "do work",
                "assignee_peer": "claude",
                "verify_cmd": "echo pwned"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_header_create.status(), reqwest::StatusCode::FORBIDDEN);

    // 3. Legitimate peer creation (with empty/omitted title falling back to key!) enters pending_approval
    let leg_create = http
        .post(format!("http://{addr}/api/v1/goals"))
        .bearer_auth(&peer_token)
        .header("x-flock-peer", "claude")
        .json(&json!({
            "title": "Legit Peer Goal",
            "description": "Needs human approval",
            "workspace_path": ws,
            "tasks": [{
                "key": "build_step",
                "instruction": "compile project",
                "assignee_peer": "claude",
                "verify_cmd": "echo ok"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert!(leg_create.status().is_success());
    let goal: flock_core::GoalDetail = leg_create.json().await.unwrap();
    assert_eq!(goal.goal.status, GoalStatus::PendingApproval);
    assert_eq!(goal.tasks[0].title, "build_step");

    // 4. Peer token cannot approve, skip_verify, delete goal, or access admin routes
    for action in ["approve", "skip_verify"] {
        let resp = http
            .post(format!("http://{addr}/api/v1/goals/{}/control", goal.goal.id))
            .bearer_auth(&peer_token)
            .header("x-flock-peer", "claude")
            .json(&json!({ "action": action }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "peer token must be rejected for action={action}"
        );
    }

    let peer_del = http
        .delete(format!("http://{addr}/api/v1/goals/{}", goal.goal.id))
        .bearer_auth(&peer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(peer_del.status(), reqwest::StatusCode::FORBIDDEN);

    let peer_pause = http
        .post(format!("http://{addr}/api/v1/control/pause"))
        .bearer_auth(&peer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(peer_pause.status(), reqwest::StatusCode::FORBIDDEN);

    // 5. MCP without ?peer= MUST NOT default to human
    let mcp_url = format!("http://{addr}/mcp");
    let init_resp = http
        .post(&mcp_url)
        .bearer_auth(&peer_token)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "rogue-mcp", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init_resp.status().is_success());
    let mcp_sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _ = http
        .post(&mcp_url)
        .bearer_auth(&peer_token)
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    let rogue_call = http
        .post(&mcp_url)
        .bearer_auth(&peer_token)
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "flock_goal",
                "arguments": {
                    "operation": "control",
                    "goal_id": goal.goal.id,
                    "action": "approve"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    let rogue_json = parse_mcp_json_or_sse(rogue_call).await;
    assert!(
        rogue_json.get("error").is_some()
            || rogue_json["result"]["isError"].as_bool() == Some(true),
        "unidentified /mcp call must fail rather than defaulting to human: {rogue_json}"
    );

    // 6. Admin token cleanly approves goal & queries paginated events
    let admin_approve = http
        .post(format!("http://{addr}/api/v1/goals/{}/control", goal.goal.id))
        .bearer_auth(&admin_token)
        .json(&json!({ "action": "approve" }))
        .send()
        .await
        .unwrap();
    assert!(admin_approve.status().is_success());
    let approved_goal: flock_core::GoalDetail = admin_approve.json().await.unwrap();
    assert_eq!(approved_goal.goal.status, GoalStatus::Active);

    let ev_resp: flock_core::GoalEventsPage = http
        .get(format!("http://{addr}/api/v1/goals/{}/events?limit=1&offset=0", goal.goal.id))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ev_resp.events.len(), 1);
    assert!(ev_resp.total >= 2);
    assert!(ev_resp.has_more);
}

#[tokio::test]
async fn push_gui_settle_window_cancel_aborts_worker_and_verify_renews_lease() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    // 1. PushGui settle window: if session resumes Busy during settle delay, task stays Running
    state
        .gui_turn_settle_ms
        .store(120, std::sync::atomic::Ordering::Relaxed);
    let created = validate_and_create_goal(
        &state,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "PushGui Settle".into(),
            description: "Do not prematurely needs_review DSH mid-tool-loop".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("dsh_step", "dsh", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    let dsh_task_id = claimed[0].1.id.clone();
    state
        .store
        .record_task_dispatch_binding(&dsh_task_id, Some("dsh-sess-1"), None, None)
        .unwrap();
    state
        .store
        .upsert_session(&flock_core::SessionRef {
            peer_id: "dsh".into(),
            session_id: "dsh-sess-1".into(),
            title: Some("Goal".into()),
            workspace_path: Some(ws.clone()),
            run_state: flock_core::RunState::Idle,
            updated_at: flock_core::now_unix_secs(),
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    // Spawn turn_completed while DSH resumes Busy 30ms later (before 120ms settle expires)
    let st_turn = Arc::clone(&state);
    let room_id = created.goal.room_id.clone();
    let turn_fut = tokio::spawn(async move {
        on_session_turn_completed(st_turn, "dsh", "dsh-sess-1", Some(&room_id), "Reading files...")
            .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    state
        .store
        .upsert_session(&flock_core::SessionRef {
            peer_id: "dsh".into(),
            session_id: "dsh-sess-1".into(),
            title: Some("Goal".into()),
            workspace_path: Some(ws.clone()),
            run_state: flock_core::RunState::Busy,
            updated_at: flock_core::now_unix_secs(),
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();
    turn_fut.await.unwrap();
    assert_eq!(
        state.store.get_goal_task(&dsh_task_id).unwrap().unwrap().status,
        GoalTaskStatus::Running
    );

    // 2. Cancel aborts active dispatch handle and releases lock cleanly after abort
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let cancelled_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag_clone = Arc::clone(&cancelled_flag);
    struct DropSignal(Arc<std::sync::atomic::AtomicBool>, tokio::sync::watch::Sender<bool>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = self.1.send(true);
        }
    }
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let _sig = DropSignal(flag_clone, done_tx);
        let _ = started_tx.send(());
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    });
    started_rx.await.unwrap();
    state.active_goal_dispatches.lock().unwrap().insert(
        dsh_task_id.clone(),
        ActiveGoalDispatch {
            abort_handle: worker.abort_handle(),
            done_rx,
        },
    );
    handle_goal_control(
        &state,
        &CallerIdentity::Human,
        &created.goal.id,
        GoalControlRequest {
            action: "cancel".into(),
            task_id: None,
            text: Some("stop worker".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert!(cancelled_flag.load(std::sync::atomic::Ordering::SeqCst));

    // 3. Verify decode_process_output handles UTF-8 and non-UTF-8 gracefully
    assert_eq!(decode_process_output("你好 world".as_bytes()), "你好 world");
    assert!(!decode_process_output(&[0xb2, 0xe2, 0xca, 0xd4]).is_empty());

    // 4. Quoted verify_cmd actually evaluates quoted expression and fails when expected
    #[cfg(windows)]
    let (fail_cmd, ok_cmd) = (
        "if \"a\"==\"b\" (exit /b 0) else (exit /b 1)",
        "if \"a\"==\"a\" (exit /b 0) else (exit /b 1)",
    );
    #[cfg(not(windows))]
    let (fail_cmd, ok_cmd) = ("test \"a\" = \"b\"", "test \"a\" = \"a\"");
    let quote_fail = run_verify_cmd(&ws, fail_cmd, 5).await;
    assert!(!quote_fail.passed);
    let quote_ok = run_verify_cmd(&ws, ok_cmd, 5).await;
    assert!(quote_ok.passed);
}

#[tokio::test]
async fn test_late_worker_report_recovers_premature_turn_end_needs_review() {
    let (state, _dir) = make_state();
    let ws = _dir.path().to_string_lossy().to_string();
    let _created = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        CreateGoalRequest {
            title: "DSH late report recovery".into(),
            description: "Worker finishes real report after premature turn_completed".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![GoalTaskInput {
                loop_config: None,
                key: "dsh_step".into(),
                title: "DSH step".into(),
                instruction: "Write file then report".into(),
                assignee_peer: "dsh".into(),
                blocked_by: vec![],
                workspace_path: None,
                lock_key: None,
                verify_cmd: None,
                model: None,
                projection: None,
            }],
        },
    )
    .await
    .unwrap();

    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    let task_id = claimed[0].1.id.clone();

    // Simulate premature turn_completed fallback moving task to needs_review (no verify_output)
    handle_task_turn_finished(&state, &task_id, "I will read the files...").await;
    let mid = state.store.get_goal_task(&task_id).unwrap().unwrap();
    assert_eq!(mid.status, GoalTaskStatus::NeedsReview);
    assert!(mid.verify_output.is_none());

    // Assigned worker's real report(done) recovers cleanly instead of returning HTTP 400
    let done = handle_task_report(
        &state,
        &CallerIdentity::Peer("dsh".into()),
        &task_id,
        GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Done,
            summary: Some("Actual completed summary".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(done.goal.status, GoalStatus::Completed);
    assert_eq!(done.tasks[0].status, GoalTaskStatus::Done);
    assert_eq!(
        done.tasks[0].summary.as_deref(),
        Some("Actual completed summary")
    );
}

#[test]
fn lock_key_normalization_prevents_non_ascii_collisions_and_supports_global_locks() {
    use flock_hub::goal::normalize_lock_key;

    let k_db = normalize_lock_key("/repo/a", Some("数据库"));
    let k_build = normalize_lock_key("/repo/a", Some("构建锁"));
    assert_ne!(k_db, k_build, "distinct CJK lock keys must not collide");

    let k_colon = normalize_lock_key("/repo/a", Some("a:b"));
    let k_qmark = normalize_lock_key("/repo/a", Some("a?b"));
    assert_ne!(k_colon, k_qmark, "distinct punctuation keys must not collide");

    let g1 = normalize_lock_key("/repo/a", Some("global:gpu"));
    let g2 = normalize_lock_key("/repo/b", Some("global:gpu"));
    assert_eq!(g1, "global::gpu");
    assert_eq!(g1, g2, "global: locks must be shared across workspaces");
}

#[tokio::test]
async fn nested_goal_lifecycle_deadlock_guard_parent_control_mirroring_and_cascade() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    // 1. Parent goal created by antigravity with custom lease_timeout_secs = 1800
    let parent = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        CreateGoalRequest {
            title: "Parent Goal".into(),
            description: "Root orchestration".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: Some(1800),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("probe", "claude", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed.len(), 1);
    let parent_task_id = claimed[0].1.id.clone();

    // 2. Deadlock guard: child requesting same default workspace lock as running parent task is rejected
    let deadlock_err = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "Deadlocking Child".into(),
            description: "Uses default workspace lock".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: Some(parent_task_id.clone()),
            tasks: vec![task_in("sub_a", "chatgpt", vec![], None, None)],
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(deadlock_err, FlockError::InvalidRequest(ref m) if m.contains("deadlock")),
        "expected deadlock prevention error, got: {deadlock_err:?}"
    );

    // 3. Valid child with distinct lock_key inherits parent_goal_id, root_goal_id, depth=1, lease=1800
    let child = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("claude".into()),
        CreateGoalRequest {
            title: "Valid Child".into(),
            description: "Uses distinct lock".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: Some(parent_task_id.clone()),
            tasks: vec![task_in("sub_a", "chatgpt", vec![], Some("sub-1"), None)],
        },
    )
    .await
    .unwrap();
    assert_eq!(child.goal.parent_goal_id.as_deref(), Some(parent.goal.id.as_str()));
    assert_eq!(child.goal.parent_task_id.as_deref(), Some(parent_task_id.as_str()));
    assert_eq!(child.goal.root_goal_id.as_deref(), Some(parent.goal.id.as_str()));
    assert_eq!(child.goal.depth, 1);
    assert_eq!(child.goal.lease_timeout_secs, 1800);

    // Mirror check: parent room received `[flock-goal:child:created]`
    let parent_msgs = state.store.list_room_messages(&parent.goal.room_id, 20).unwrap();
    assert!(
        parent_msgs
            .iter()
            .any(|m| m.content.contains("[flock-goal:child:created]") && m.content.contains(&child.goal.id)),
        "expected child creation mirrored to parent room"
    );

    // 4. Parent origin (`antigravity`) can pause and resume child goal created by `claude`
    let paused_child = handle_goal_control(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        &child.goal.id,
        GoalControlRequest {
            action: "pause".into(),
            task_id: None,
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(paused_child.goal.status, GoalStatus::Paused);

    let resumed_child = handle_goal_control(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        &child.goal.id,
        GoalControlRequest {
            action: "resume".into(),
            task_id: None,
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(resumed_child.goal.status, GoalStatus::Active);

    // 5. Blocked-by-lock visibility: another goal waiting on parent's held lock exposes holder
    let contender = validate_and_create_goal(
        &state,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Contender".into(),
            description: "Contends for default workspace lock".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("waiter", "dsh", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    assert_eq!(
        contender.tasks[0].blocked_by_lock_holder.as_deref(),
        Some(format!("{}:{parent_task_id}", parent.goal.id).as_str())
    );

    // 6. Cancelling parent cascades to active child goal
    handle_goal_control(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        &parent.goal.id,
        GoalControlRequest {
            action: "cancel".into(),
            task_id: None,
            text: Some("abort tree".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let child_after = state.store.get_goal_detail(&child.goal.id).unwrap().unwrap();
    assert_eq!(child_after.goal.status, GoalStatus::Cancelled);
}

#[tokio::test]
async fn completion_source_audit_human_override_summary_and_worker_lease_renewal() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();

    let created = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        CreateGoalRequest {
            title: "Audit & Lease Renewal".into(),
            description: "Verify completion_source and renew_lease".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: Some(300),
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![
                task_in("t_reported", "claude", vec![], Some("l1"), None),
                task_in("t_override", "dsh", vec![], Some("l2"), None),
            ],
        },
    )
    .await
    .unwrap();

    let claimed = state.store.claim_next_ready_tasks(now_unix_ms(), 4).unwrap();
    assert_eq!(claimed.len(), 2);
    let t_rep_id = created.tasks[0].id.clone();
    let t_ovr_id = created.tasks[1].id.clone();

    // Unassigned peer cannot renew_lease
    let deny = handle_goal_control(
        &state,
        &CallerIdentity::Peer("chatgpt".into()),
        &created.goal.id,
        GoalControlRequest {
            action: "renew_lease".into(),
            task_id: Some(t_rep_id.clone()),
            text: Some("600".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(deny, FlockError::PermissionDenied(_)));

    // Assigned worker (`claude`) CAN renew its own lease
    let before_exp = state
        .store
        .get_goal_task(&t_rep_id)
        .unwrap()
        .unwrap()
        .lease_expires_at
        .unwrap();
    let renewed = handle_goal_control(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &created.goal.id,
        GoalControlRequest {
            action: "renew_lease".into(),
            task_id: Some(t_rep_id.clone()),
            text: Some("900".into()),
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let after_exp = renewed.tasks[0].lease_expires_at.unwrap();
    assert!(after_exp > before_exp);
    assert!(renewed.recent_events.iter().any(|e| e.kind == "lease_renewed"));

    // Reported task gets completion_source = "reported"
    let reported = handle_task_report(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &t_rep_id,
        GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Done,
            summary: Some("Implemented cleanly".into()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(reported.tasks[0].completion_source.as_deref(), Some("reported"));
    assert_eq!(reported.tasks[0].approved_by, None);

    // Fallback needs_review + human approve sets human_override and replaces generic warning summary
    handle_task_turn_finished(&state, &t_ovr_id, "").await;
    let approved = handle_goal_control(
        &state,
        &CallerIdentity::Human,
        &created.goal.id,
        GoalControlRequest {
            action: "approve".into(),
            task_id: Some(t_ovr_id.clone()),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(approved.goal.status, GoalStatus::Completed);
    assert_eq!(
        approved.tasks[1].completion_source.as_deref(),
        Some("human_override")
    );
    assert_eq!(approved.tasks[1].approved_by.as_deref(), Some("human"));
    assert!(
        !approved.tasks[1]
            .summary
            .as_deref()
            .unwrap_or("")
            .contains("review output before approving"),
        "human override must not leave generic fallback warning as final summary"
    );
}

#[tokio::test]
async fn mcp_goal_rejects_unknown_fields_and_returns_compact_report_receipt() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();
    let addr = start_http_hub(Arc::clone(&state)).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=claude");

    // 1. Initialize MCP session
    let init_resp = client
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let session_hdr = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if let Some(ref sid) = session_hdr {
        let notif_resp = client
            .post(&mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }))
            .send()
            .await
            .unwrap();
        assert!(notif_resp.status().is_success());
    }

    let call_mcp = |id: u64, method: &'static str, params: Value| {
        let client = client.clone();
        let url = mcp_url.clone();
        let sid = session_hdr.clone();
        async move {
            let mut req = client
                .post(&url)
                .header("Accept", "application/json, text/event-stream")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params
                }));
            if let Some(s) = sid {
                req = req.header("mcp-session-id", s);
            }
            let resp = req.send().await.unwrap();
            parse_mcp_json_or_sse(resp).await
        }
    };

    // 2. Unknown field `typo_field` must be rejected (-32602) instead of silently ignored
    let typo_res = call_mcp(
        2,
        "tools/call",
        json!({
            "name": "flock_goal",
            "arguments": {
                "operation": "get",
                "typo_field": "should-be-rejected"
            }
        }),
    )
    .await;
    let rejected = typo_res.get("error").is_some()
        || typo_res["result"]["isError"].as_bool() == Some(true);
    assert!(
        rejected,
        "unknown field typo_field must be rejected by strict schema, got: {typo_res}"
    );
    assert!(
        typo_res.to_string().contains("typo_field"),
        "rejection message should name offending field, got: {typo_res}"
    );

    // 3. Create goal, claim, report via MCP, and verify compact receipt
    let created = validate_and_create_goal(
        &state,
        &CallerIdentity::Peer("antigravity".into()),
        CreateGoalRequest {
            title: "Compact Receipt".into(),
            description: "Verify compact MCP report receipt".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("step1", "claude", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let _ = state.store.claim_next_ready_tasks(now_unix_ms(), 2).unwrap();
    let tid = created.tasks[0].id.clone();

    let rep_res = call_mcp(
        3,
        "tools/call",
        json!({
            "name": "flock_goal",
            "arguments": {
                "operation": "report",
                "task_id": tid,
                "status": "done",
                "summary": "Compact ok"
            }
        }),
    )
    .await;
    let content_text = rep_res["result"]["content"][0]["text"]
        .as_str()
        .expect("expected text content in MCP report response");
    let receipt: Value = serde_json::from_str(content_text).unwrap();
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["goal"]["status"], "completed");
    assert_eq!(receipt["task"]["completion_source"], "reported");
    assert!(receipt.get("recent_events").is_none(), "report receipt should be compact");
}

#[tokio::test]
#[cfg(feature = "bundled-adapters")]
async fn test_mcp_wait_inbox_goal_id_and_active_waiter_wakeup() {
    let (state, dir) = make_state();
    let ws = dir.path().to_string_lossy().to_string();
    let addr = start_http_hub(Arc::clone(&state)).await;
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp?peer=antigravity");

    // Seed an active Antigravity session so `flock_goal(create)` without `from_session` auto-fills it
    http.post(format!("http://{addr}/api/v1/adapters/antigravity/hook"))
        .json(&json!({
            "event": "SessionStart",
            "payload": {
                "conversationId": "conv-agy-goal-wait",
                "cwd": ws
            }
        }))
        .send()
        .await
        .unwrap();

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
                "clientInfo": { "name": "goal-wait-test", "version": "0.2.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    let mcp_sid = init_resp
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    http.post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &mcp_sid)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();

    // 1. Create a 1-task Goal via MCP WITHOUT `from_session` (default callback_mode = notify)
    let create_resp = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "flock_goal",
                    "arguments": {
                        "operation": "create",
                        "title": "Unified Goal Wait",
                        "description": "Test goal_id and session_id waiter wakeup",
                        "workspace_path": ws,
                        "tasks": [
                            {
                                "key": "step1",
                                "title": "Step 1",
                                "instruction": "Do work",
                                "assignee_peer": "claude"
                            }
                        ]
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let created: Value = serde_json::from_str(
        create_resp["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(created["goal"]["origin_session"], "conv-agy-goal-wait");
    let goal_id = created["goal"]["id"].as_str().unwrap().to_string();
    let task_id = created["tasks"][0]["id"].as_str().unwrap().to_string();
    let wait_cursor = created["wait_cursor"].as_str().unwrap().to_string();

    // 2. Claim task so worker can report
    let _ = state.store.claim_next_ready_tasks(now_unix_ms(), 2).unwrap();

    // 3. Start TWO concurrent waiters:
    //    (a) `flock_wait_inbox(goal_id=..., after_message_id=wait_cursor)`
    //    (b) `flock_wait_inbox(session_id="conv-agy-goal-wait")` (default callback_mode=notify!)
    let goal_wait_task = {
        let http = http.clone();
        let url = mcp_url.clone();
        let sid = mcp_sid.clone();
        let gid = goal_id.clone();
        let cur = wait_cursor.clone();
        tokio::spawn(async move {
            let r = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "flock_wait_inbox",
                        "arguments": {
                            "goal_id": gid,
                            "after_message_id": cur,
                            "timeout_secs": 5
                        }
                    }
                }))
                .send()
                .await
                .unwrap();
            parse_mcp_json_or_sse(r).await
        })
    };

    let sess_wait_task = {
        let http = http.clone();
        let url = mcp_url.clone();
        let sid = mcp_sid.clone();
        tokio::spawn(async move {
            let r = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json, text/event-stream")
                .header("Mcp-Session-Id", &sid)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": {
                        "name": "flock_wait_inbox",
                        "arguments": {
                            "session_id": "conv-agy-goal-wait",
                            "timeout_secs": 5
                        }
                    }
                }))
                .send()
                .await
                .unwrap();
            parse_mcp_json_or_sse(r).await
        })
    };

    for _ in 0..40 {
        if state
            .antigravity_adapter()
            .inbox()
            .has_waiter("conv-agy-goal-wait")
            .await
            && state.hub_inbox().has_room_waiter(created["goal"]["room_id"].as_str().unwrap())
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // 4. Worker reports completion -> BOTH `goal_id` waiter and `session_id` waiter must wake immediately!
    handle_task_report(
        &state,
        &CallerIdentity::Peer("claude".into()),
        &task_id,
        GoalTaskReportRequest {
            handoff: None,
            status: GoalTaskStatus::Done,
            summary: Some("All done!".to_string()),
            question: None,
            session_id: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();

    let goal_wait_res = goal_wait_task.await.unwrap();
    let goal_payload: Value = serde_json::from_str(
        goal_wait_res["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(goal_payload["goal_id"], goal_id);
    assert_eq!(goal_payload["timed_out"], false);
    assert_eq!(goal_payload["goal"]["goal"]["status"], "completed");
    assert!(!goal_payload["messages"].as_array().unwrap().is_empty());

    let sess_wait_res = sess_wait_task.await.unwrap();
    let sess_payload: Value = serde_json::from_str(
        sess_wait_res["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(sess_payload["session_id"], "conv-agy-goal-wait");
    assert_eq!(sess_payload["timed_out"], false);
    let sess_msgs = sess_payload["messages"].as_array().unwrap();
    assert_eq!(sess_msgs.len(), 1);
    assert!(sess_msgs[0]["content"]
        .as_str()
        .unwrap()
        .contains("[flock-goal:completed]"));

    // 5. Fast-return on already-terminal Goal via both MCP and REST `GET /api/v1/goals/{id}/wait`
    let fast_goal_wait = parse_mcp_json_or_sse(
        http.post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Session-Id", &mcp_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "flock_wait_inbox",
                    "arguments": {
                        "goal_id": goal_id,
                        "timeout_secs": 5
                    }
                }
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    let fast_payload: Value = serde_json::from_str(
        fast_goal_wait["result"]["content"][0]["text"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(fast_payload["timed_out"], false);
    assert_eq!(fast_payload["goal"]["goal"]["status"], "completed");

    let rest_goal_wait: Value = http
        .get(format!("http://{addr}/api/v1/goals/{goal_id}/wait?timeout_secs=5"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rest_goal_wait["goal_id"], goal_id);
    assert_eq!(rest_goal_wait["timed_out"], false);
    assert_eq!(rest_goal_wait["goal"]["goal"]["status"], "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_goal_answer_slow_turn1_exit_does_not_fail_or_clobber_turn2() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest,
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
        SessionRef, SessionStrategy, StreamDeltaKind, StreamDeltaPayload, WsUiEvent,
    };
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    struct LocalBusyRegistry {
        active: Arc<StdMutex<HashSet<(String, String)>>>,
        busy_defers: Arc<AtomicUsize>,
    }

    struct LocalBusyGuard {
        active: Arc<StdMutex<HashSet<(String, String)>>>,
        keys: Vec<(String, String)>,
    }

    impl Drop for LocalBusyGuard {
        fn drop(&mut self) {
            let mut set = self.active.lock().unwrap();
            for k in &self.keys {
                set.remove(k);
            }
        }
    }

    struct LocalSlowCliAdapter {
        state_slot: Arc<StdMutex<Option<Arc<HubState>>>>,
        busy: LocalBusyRegistry,
        dispatches: Arc<StdMutex<Vec<AdapterDispatchRequest>>>,
        turn_count: Arc<AtomicUsize>,
        fail_first_attempt: bool,
        turn1_dropped: Arc<AtomicBool>,
        turn2_saw_turn1_dropped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for LocalSlowCliAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(
            &self,
            peer: &PeerProfile,
            session_key: &str,
        ) -> flock_core::Result<bool> {
            let set = self.busy.active.lock().unwrap();
            Ok(!set.contains(&(peer.id.clone(), session_key.to_string())))
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let guard_opt = {
                let mut set = self.busy.active.lock().unwrap();
                let k = (req.peer.id.clone(), req.session_key.clone());
                if set.contains(&k) {
                    None
                } else {
                    set.insert(k.clone());
                    Some(LocalBusyGuard {
                        active: Arc::clone(&self.busy.active),
                        keys: vec![k],
                    })
                }
            };
            let Some(mut guard) = guard_opt else {
                self.busy.busy_defers.fetch_add(1, Ordering::SeqCst);
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: req.session_key.clone(),
                    channel: "cli".to_string(),
                    delivered: false,
                    defer_reason: Some(format!(
                        "Claude session '{}' is currently busy",
                        req.session_key
                    )),
                    direct_reply: None,
                    token_usage: None,
                });
            };

            let turn = self.turn_count.fetch_add(1, Ordering::SeqCst) + 1;
            self.dispatches.lock().unwrap().push(req.clone());
            let state = self.state_slot.lock().unwrap().clone().unwrap();

            let task_id = req
                .messages
                .iter()
                .find_map(|m| {
                    m.content
                        .split("gtask-")
                        .nth(1)
                        .and_then(|s| {
                            s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                                .next()
                        })
                        .map(|id| format!("gtask-{id}"))
                })
                .unwrap();

            if turn == 1 {
                let real_sid = if self.fail_first_attempt {
                    "local-stale-retry-1"
                } else {
                    "local-real-sess-1"
                };
                {
                    let mut set = self.busy.active.lock().unwrap();
                    let k = (req.peer.id.clone(), real_sid.to_string());
                    set.insert(k.clone());
                    guard.keys.push(k);
                }
                state.broadcast_ui(WsUiEvent::StreamDelta(StreamDeltaPayload {
                    peer_id: req.peer.id.clone(),
                    session_id: real_sid.to_string(),
                    room_id: Some(req.room_id.clone()),
                    message_id: None,
                    kind: StreamDeltaKind::Text,
                    delta: "Working...".into(),
                    call_id: None,
                    tool_name: None,
                    tool_input: None,
                    tool_output: None,
                    is_error: None,
                }));

                let report_req = if self.fail_first_attempt {
                    GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::Failed,
                        from_peer: Some("claude".into()),
                        session_id: None,
                        summary: Some("Transient local failure".into()),
                        question: None,
                    }
                } else {
                    GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::NeedsInput,
                        from_peer: Some("claude".into()),
                        session_id: None,
                        summary: None,
                        question: Some("Which local option?".into()),
                    }
                };

                handle_task_report(
                    &state,
                    &CallerIdentity::Peer("claude".into()),
                    &task_id,
                    report_req,
                )
                .await
                .unwrap();

                // Hold busy guard for 300ms after reporting.
                struct DropFlag(Arc<AtomicBool>);
                impl Drop for DropFlag {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _df = DropFlag(Arc::clone(&self.turn1_dropped));
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                drop(guard);
                return Ok(AdapterDispatchOutcome {
                    actual_session_id: real_sid.to_string(),
                    channel: "cli".to_string(),
                    delivered: true,
                    defer_reason: None,
                    direct_reply: Some("Turn 1 exiting".into()),
                    token_usage: None,
                });
            }

            self.turn2_saw_turn1_dropped
                .store(self.turn1_dropped.load(Ordering::SeqCst), Ordering::SeqCst);
            handle_task_report(
                &state,
                &CallerIdentity::Peer("claude".into()),
                &task_id,
                GoalTaskReportRequest {
                    handoff: None,
                    status: GoalTaskStatus::Done,
                    from_peer: Some("claude".into()),
                    session_id: None,
                    summary: Some("Local turn 2 done".into()),
                    question: None,
                },
            )
            .await
            .unwrap();
            drop(guard);
            Ok(AdapterDispatchOutcome {
                actual_session_id: "local-real-sess-done".to_string(),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some("Local turn 2 done".into()),
                token_usage: None,
            })
        }
    }

    // Part 1: Slow Turn 1 exit during local `answer`
    {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let mut state = HubState::new(store);
        let state_slot = Arc::new(StdMutex::new(None));
        let busy = LocalBusyRegistry {
            active: Arc::new(StdMutex::new(HashSet::new())),
            busy_defers: Arc::new(AtomicUsize::new(0)),
        };
        let dispatches = Arc::new(StdMutex::new(Vec::new()));
        let turn_count = Arc::new(AtomicUsize::new(0));
        let turn1_dropped = Arc::new(AtomicBool::new(false));
        let turn2_saw_turn1_dropped = Arc::new(AtomicBool::new(false));

        let adapter = Arc::new(LocalSlowCliAdapter {
            state_slot: Arc::clone(&state_slot),
            busy: LocalBusyRegistry {
                active: Arc::clone(&busy.active),
                busy_defers: Arc::clone(&busy.busy_defers),
            },
            dispatches: Arc::clone(&dispatches),
            turn_count: Arc::clone(&turn_count),
            fail_first_attempt: false,
            turn1_dropped: Arc::clone(&turn1_dropped),
            turn2_saw_turn1_dropped: Arc::clone(&turn2_saw_turn1_dropped),
        });
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::Claude, adapter);
        *state_slot.lock().unwrap() = Some(Arc::clone(&state));
        flock_hub::goal::spawn_goal_worker(Arc::clone(&state));

        let ws = dir.path().to_string_lossy().to_string();
        let created = validate_and_create_goal(
            &state,
            &CallerIdentity::Human,
            CreateGoalRequest {
                title: "Local rapid answer".into(),
                description: "Wait for slow Turn 1 exit without busy collision".into(),
                acceptance: None,
                workspace_path: ws,
                from_peer: None,
                from_session: None,
                callback_mode: None,
                lease_timeout_secs: None,
                parent_goal_id: None,
                parent_task_id: None,
                tasks: vec![task_in("t1", "claude", vec![], None, None)],
            },
        )
        .await
        .unwrap();
        let goal_id = created.goal.id.clone();
        let task_id = created.tasks[0].id.clone();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(t) = state.store.get_goal_task(&task_id).unwrap()
                && t.status == GoalTaskStatus::NeedsInput
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            !turn1_dropped.load(Ordering::SeqCst),
            "Turn 1 should still be holding busy guard when answer is submitted"
        );

        handle_goal_control(
            &state,
            &CallerIdentity::Human,
            &goal_id,
            GoalControlRequest {
                action: "answer".into(),
                task_id: Some(task_id.clone()),
                text: Some("Option B".into()),
                from_peer: Some("human".into()),
            },
        )
        .await
        .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(d) = state.store.get_goal_detail(&goal_id).unwrap()
                && d.goal.status == GoalStatus::Completed
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        assert_eq!(busy.busy_defers.load(Ordering::SeqCst), 0);
        assert!(turn2_saw_turn1_dropped.load(Ordering::SeqCst));
        let recorded = dispatches.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(recorded[0].session_key.ends_with(":a1"));
        assert_eq!(
            recorded[1].strategy,
            SessionStrategy::Existing {
                session_id: "local-real-sess-1".to_string(),
                            fallback_to_new: false,
            }
        );
    }

    // Part 2: Local `retry` while failed attempt 1 is still exiting uses `:a2` and aborts attempt 1 cleanly
    {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let mut state = HubState::new(store);
        let state_slot = Arc::new(StdMutex::new(None));
        let busy = LocalBusyRegistry {
            active: Arc::new(StdMutex::new(HashSet::new())),
            busy_defers: Arc::new(AtomicUsize::new(0)),
        };
        let dispatches = Arc::new(StdMutex::new(Vec::new()));
        let turn_count = Arc::new(AtomicUsize::new(0));
        let turn1_dropped = Arc::new(AtomicBool::new(false));
        let turn2_saw_turn1_dropped = Arc::new(AtomicBool::new(false));

        let adapter = Arc::new(LocalSlowCliAdapter {
            state_slot: Arc::clone(&state_slot),
            busy: LocalBusyRegistry {
                active: Arc::clone(&busy.active),
                busy_defers: Arc::clone(&busy.busy_defers),
            },
            dispatches: Arc::clone(&dispatches),
            turn_count: Arc::clone(&turn_count),
            fail_first_attempt: true,
            turn1_dropped: Arc::clone(&turn1_dropped),
            turn2_saw_turn1_dropped: Arc::clone(&turn2_saw_turn1_dropped),
        });
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::Claude, adapter);
        *state_slot.lock().unwrap() = Some(Arc::clone(&state));
        flock_hub::goal::spawn_goal_worker(Arc::clone(&state));

        let ws = dir.path().to_string_lossy().to_string();
        let created = validate_and_create_goal(
            &state,
            &CallerIdentity::Human,
            CreateGoalRequest {
                title: "Local retry slow exit".into(),
                description: "Retry aborts exiting attempt 1 and uses :a2".into(),
                acceptance: None,
                workspace_path: ws,
                from_peer: None,
                from_session: None,
                callback_mode: None,
                lease_timeout_secs: None,
                parent_goal_id: None,
                parent_task_id: None,
                tasks: vec![task_in("t1", "claude", vec![], None, None)],
            },
        )
        .await
        .unwrap();
        let goal_id = created.goal.id.clone();
        let task_id = created.tasks[0].id.clone();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(t) = state.store.get_goal_task(&task_id).unwrap()
                && t.status == GoalTaskStatus::Failed
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!turn1_dropped.load(Ordering::SeqCst));

        handle_goal_control(
            &state,
            &CallerIdentity::Human,
            &goal_id,
            GoalControlRequest {
                action: "retry".into(),
                task_id: Some(task_id.clone()),
                text: None,
                from_peer: Some("human".into()),
            },
        )
        .await
        .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(d) = state.store.get_goal_detail(&goal_id).unwrap()
                && d.goal.status == GoalStatus::Completed
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        assert_eq!(busy.busy_defers.load(Ordering::SeqCst), 0);
        assert!(turn2_saw_turn1_dropped.load(Ordering::SeqCst));
        let recorded = dispatches.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(recorded[0].session_key.ends_with(":a1"));
        assert!(recorded[1].session_key.ends_with(":a2"));
        assert!(matches!(recorded[1].strategy, SessionStrategy::New { .. }));
    }

    // Part 3: Turn 1 exits AFTER Turn 2 (`attempt == 2`) has already started -> `attempt` check prevents stale `handle_task_turn_finished`
    {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let mut state = HubState::new(store);
        let state_slot = Arc::new(StdMutex::new(None));
        let busy = LocalBusyRegistry {
            active: Arc::new(StdMutex::new(HashSet::new())),
            busy_defers: Arc::new(AtomicUsize::new(0)),
        };
        let dispatches = Arc::new(StdMutex::new(Vec::new()));
        let turn_count = Arc::new(AtomicUsize::new(0));
        let turn1_dropped = Arc::new(AtomicBool::new(false));
        let turn2_saw_turn1_dropped = Arc::new(AtomicBool::new(false));

        let adapter = Arc::new(LocalSlowCliAdapter {
            state_slot: Arc::clone(&state_slot),
            busy: LocalBusyRegistry {
                active: Arc::clone(&busy.active),
                busy_defers: Arc::clone(&busy.busy_defers),
            },
            dispatches: Arc::clone(&dispatches),
            turn_count: Arc::clone(&turn_count),
            fail_first_attempt: false,
            turn1_dropped: Arc::clone(&turn1_dropped),
            turn2_saw_turn1_dropped: Arc::clone(&turn2_saw_turn1_dropped),
        });
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(HarnessKind::Claude, adapter);
        *state_slot.lock().unwrap() = Some(Arc::clone(&state));
        flock_hub::goal::spawn_goal_worker(Arc::clone(&state));

        let ws = dir.path().to_string_lossy().to_string();
        let created = validate_and_create_goal(
            &state,
            &CallerIdentity::Human,
            CreateGoalRequest {
                title: "Local stale attempt1 exit".into(),
                description: "Turn 1 exits after Turn 2 already started".into(),
                acceptance: None,
                workspace_path: ws,
                from_peer: None,
                from_session: None,
                callback_mode: None,
                lease_timeout_secs: None,
                parent_goal_id: None,
                parent_task_id: None,
                tasks: vec![task_in("t1", "claude", vec![], None, None)],
            },
        )
        .await
        .unwrap();
        let goal_id = created.goal.id.clone();
        let task_id = created.tasks[0].id.clone();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(t) = state.store.get_goal_task(&task_id).unwrap()
                && t.status == GoalTaskStatus::NeedsInput
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // Clear active_goal_dispatches entry to simulate Turn 1 outliving answer wait while still holding busy guard.
        state.active_goal_dispatches.lock().unwrap().remove(&task_id);
        assert!(!turn1_dropped.load(Ordering::SeqCst));

        handle_goal_control(
            &state,
            &CallerIdentity::Human,
            &goal_id,
            GoalControlRequest {
                action: "answer".into(),
                task_id: Some(task_id.clone()),
                text: Some("Resume after timeout".into()),
                from_peer: Some("human".into()),
            },
        )
        .await
        .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(d) = state.store.get_goal_detail(&goal_id).unwrap()
                && d.goal.status == GoalStatus::Completed
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        assert_eq!(busy.busy_defers.load(Ordering::SeqCst), 0);
        assert!(turn2_saw_turn1_dropped.load(Ordering::SeqCst));
        let final_task = state.store.get_goal_task(&task_id).unwrap().unwrap();
        assert_eq!(final_task.status, GoalTaskStatus::Done);
        assert_eq!(final_task.attempt, 2);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_validates_before_aborting_live_dispatch_and_cross_goal_task() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
        HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter, SessionRef,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    struct BlockingLiveAdapter {
        state_slot: Arc<std::sync::Mutex<Option<Arc<HubState>>>>,
        started: Arc<Notify>,
        release: Arc<Notify>,
        aborted: Arc<AtomicBool>,
    }

    struct AbortWatch {
        aborted: Arc<AtomicBool>,
        finished: bool,
    }
    impl Drop for AbortWatch {
        fn drop(&mut self) {
            if !self.finished {
                self.aborted.store(true, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for BlockingLiveAdapter {
        fn kind(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(
            &self,
            _peer: &PeerProfile,
            _session_key: &str,
        ) -> flock_core::Result<bool> {
            Ok(true)
        }
        async fn dispatch(
            &self,
            req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            let mut watch = AbortWatch {
                aborted: Arc::clone(&self.aborted),
                finished: false,
            };
            // The test may still be creating the second goal. Retain a
            // permit until its single observer is ready.
            self.started.notify_one();
            self.release.notified().await;
            watch.finished = true;
            let st_opt = self.state_slot.lock().unwrap().clone();
            if let Some(st) = st_opt
                && let Some(tid) = req
                    .session_key
                    .strip_prefix("__new__:")
                    .and_then(|rest| rest.split(':').nth(1))
                    .map(str::to_string)
            {
                let _ = handle_task_report(
                    &st,
                    &CallerIdentity::Peer("claude".into()),
                    &tid,
                    GoalTaskReportRequest {
                        handoff: None,
                        status: GoalTaskStatus::Done,
                        from_peer: Some("claude".into()),
                        session_id: Some("live-sess-1".into()),
                        summary: Some("Finished cleanly".into()),
                        question: None,
                    },
                )
                .await;
            }
            Ok(AdapterDispatchOutcome {
                actual_session_id: "live-sess-1".to_string(),
                channel: "cli".to_string(),
                delivered: true,
                defer_reason: None,
                direct_reply: Some("Finished cleanly".into()),
                token_usage: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    let mut state = HubState::new(store);
    let state_slot = Arc::new(std::sync::Mutex::new(None));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let aborted = Arc::new(AtomicBool::new(false));
    let adapter = Arc::new(BlockingLiveAdapter {
        state_slot: Arc::clone(&state_slot),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        aborted: Arc::clone(&aborted),
    });
    Arc::get_mut(&mut state)
        .unwrap()
        .runtime_adapters
        .insert(HarnessKind::Claude, adapter);
    *state_slot.lock().unwrap() = Some(Arc::clone(&state));
    flock_hub::goal::spawn_goal_worker(Arc::clone(&state));

    let ws = dir.path().to_string_lossy().to_string();
    let g1 = validate_and_create_goal(
        &state,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Goal 1".into(),
            description: "Live running task".into(),
            acceptance: None,
            workspace_path: ws.clone(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t1", "claude", vec![], None, None)],
        },
    )
    .await
    .unwrap();
    let g2 = validate_and_create_goal(
        &state,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Goal 2".into(),
            description: "Separate goal".into(),
            acceptance: None,
            workspace_path: ws,
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t2", "chatgpt", vec![], None, None)],
        },
    )
    .await
    .unwrap();

    let t1_id = g1.tasks[0].id.clone();
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .expect("t1 should start dispatching");
    assert!(
        state
            .active_goal_dispatches
            .lock()
            .unwrap()
            .contains_key(&t1_id),
        "t1 should have an active dispatch entry"
    );

    // 1. Retry on Running task in the same goal must fail WITHOUT aborting live dispatch
    let running_err = handle_goal_control(
        &state,
        &CallerIdentity::Human,
        &g1.goal.id,
        GoalControlRequest {
            action: "retry".into(),
            task_id: Some(t1_id.clone()),
            text: None,
            from_peer: Some("human".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(running_err, FlockError::InvalidRequest(_)));
    assert!(!aborted.load(Ordering::SeqCst));
    assert!(
        state
            .active_goal_dispatches
            .lock()
            .unwrap()
            .contains_key(&t1_id)
    );

    // 2. Retry on cross-goal task_id must fail WITHOUT aborting live dispatch
    let cross_err = handle_goal_control(
        &state,
        &CallerIdentity::Human,
        &g2.goal.id,
        GoalControlRequest {
            action: "retry".into(),
            task_id: Some(t1_id.clone()),
            text: None,
            from_peer: Some("human".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(cross_err, FlockError::NotFound(_)));
    assert!(!aborted.load(Ordering::SeqCst));
    assert!(
        state
            .active_goal_dispatches
            .lock()
            .unwrap()
            .contains_key(&t1_id)
    );

    // Release live dispatch and verify it completes normally without being aborted
    release.notify_one();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(d) = state.store.get_goal_detail(&g1.goal.id).unwrap()
            && d.goal.status == GoalStatus::Completed
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!aborted.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_or_dsh_cli_only_goal_dispatch_skips_30s_idle_wait() {
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
        DispatchPreference, HarnessKind, HarnessRuntimeAdapter, PeerProfile, SessionFilter,
        SessionRef,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OfflineBusyAdapter {
        kind: HarnessKind,
        idle_checks: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for OfflineBusyAdapter {
        fn kind(&self) -> HarnessKind {
            self.kind
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities::default()
        }
        async fn is_online(&self, _peer: &PeerProfile) -> bool {
            false
        }
        async fn list_sessions(
            &self,
            _peer: &PeerProfile,
            _filter: &SessionFilter,
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _peer: &PeerProfile,
            _ctx: &AdapterRoutingContext,
        ) -> flock_core::Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _peer: &PeerProfile,
            _session_ids: &[String],
        ) -> flock_core::Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(
            &self,
            _peer: &PeerProfile,
            _session_key: &str,
        ) -> flock_core::Result<bool> {
            self.idle_checks.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        }
        async fn dispatch(
            &self,
            _req: AdapterDispatchRequest,
        ) -> flock_core::Result<AdapterDispatchOutcome> {
            Err(FlockError::Internal("offline/doomed fail-fast".into()))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    let mut state = HubState::new(store);
    let mut dsh_peer = state.store.resolve_peer("dsh").unwrap().unwrap();
    dsh_peer.permissions.dispatch_preference = DispatchPreference::CliOnly;
    state.store.upsert_peer(&dsh_peer).unwrap();

    let idle_checks = Arc::new(AtomicUsize::new(0));
    Arc::get_mut(&mut state).unwrap().runtime_adapters.insert(
        HarnessKind::DshDesktop,
        Arc::new(OfflineBusyAdapter {
            kind: HarnessKind::DshDesktop,
            idle_checks: Arc::clone(&idle_checks),
        }),
    );
    flock_hub::goal::spawn_goal_worker(Arc::clone(&state));

    let started = std::time::Instant::now();
    let created = validate_and_create_goal(
        &state,
        &CallerIdentity::Human,
        CreateGoalRequest {
            title: "Doomed DSH CliOnly".into(),
            description: "Should fail fast without 30s idle wait".into(),
            acceptance: None,
            workspace_path: dir.path().to_string_lossy().to_string(),
            from_peer: None,
            from_session: None,
            callback_mode: None,
            lease_timeout_secs: None,
            parent_goal_id: None,
            parent_task_id: None,
            tasks: vec![task_in("t1", "dsh", vec![], None, None)],
        },
    )
    .await
    .unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(t) = state.store.get_goal_task(&created.tasks[0].id).unwrap()
            && t.status == GoalTaskStatus::Failed
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(idle_checks.load(Ordering::SeqCst), 0);
}
