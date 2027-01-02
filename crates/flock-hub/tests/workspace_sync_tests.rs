use flock_core::{
    CreateFederationTokenRequest, FederationConfig, FederationListenMode, ProjectionRole,
    RemoteHubMode, RemoteHubRecord, UpdateFederationConfigRequest,
};
use flock_hub::build_router;
use flock_hub::federation::{handle_federation_rpc, FederationCallerContext};
use flock_hub::state::HubState;
use flock_hub::workspace_sync::{
    apply_origin_candidate, build_storage_summary, delete_projection_and_gc,
    preview_local_workspace, pull_candidate_for_projection, seed_projection_to_remote,
    SeedProjectionRequest,
};
use flock_store::FlockStore;
use serde_json::{json, Value};
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;

// Projection storage is process-wide. Give each test its own process so parallel
// Hubs can use a shared home within a case without changing another case's home.
fn in_isolated_home() -> bool {
    const CASE: &str = "FLOCK_WORKSPACE_TEST_CASE";
    let thread = std::thread::current();
    let case = thread.name().expect("libtest case name");
    if std::env::var(CASE).as_deref() == Ok(case) {
        return true;
    }
    let home = TempDir::new().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", case, "--color", "never"])
        .env(CASE, case)
        .env("FLOCK_HOME", home.path().join("flock-home"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{case} failed in isolated home: {stdout}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    false
}

async fn spawn_test_hub(
    tmp: &TempDir,
    node_id: &str,
    fed_cfg: FederationConfig,
    admin_token: Option<String>,
) -> (Arc<HubState>, String) {
    let db = tmp.path().join(format!("{node_id}.db"));
    let store = FlockStore::open(&db).unwrap();
    let cfg_path = tmp.path().join(format!("{node_id}-fed.json"));
    let _ = fs::write(&cfg_path, serde_json::to_vec_pretty(&fed_cfg).unwrap());
    let state = HubState::with_tokens(store, Some(format!("peer-{node_id}")), admin_token);
    // Push desired federation config via update_config / direct config helper.
    let _ = state
        .federation
        .update_config(UpdateFederationConfigRequest {
            enabled: Some(fed_cfg.enabled),
            listen_mode: Some(fed_cfg.listen_mode),
            workspace_projection_enabled: Some(fed_cfg.workspace_projection_enabled),
            projection_auto_apply: Some(fed_cfg.projection_auto_apply),
            projection_max_file_bytes: Some(fed_cfg.projection_max_file_bytes),
            projection_max_bytes: Some(fed_cfg.projection_max_bytes),
            projection_max_total_bytes: Some(fed_cfg.projection_max_total_bytes),
            projection_sandbox_ttl_secs: Some(fed_cfg.projection_sandbox_ttl_secs),
            ..Default::default()
        })
        .await;
    for tok in fed_cfg.inbound_tokens {
        let _ = state
            .federation
            .create_inbound_token(CreateFederationTokenRequest {
                label: tok.label,
                remote_node_id: tok.remote_node_id,
                scopes: Some(tok.scopes),
                preset: None,
            })
            .await;
    }

    let router = build_router(Arc::clone(&state))
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    state.federation.set_live_bind_addr(addr).await;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (state, format!("http://127.0.0.1:{}", addr.port()))
}

#[tokio::test]
async fn workspace_projection_scopes_default_off_and_unknown_rpc_fail_closed() {
    if !in_isolated_home() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    let cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        workspace_projection_enabled: false,
        ..Default::default()
    };
    let (worker, worker_url) = spawn_test_hub(&tmp, "worker-auth", cfg, Some("adm".into())).await;

    // Mint a legacy wildcard token ("federation") and an explicit workspace token.
    let wildcard_tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "legacy-full".into(),
            remote_node_id: Some("origin-1".into()),
            scopes: Some(vec!["federation".into()]),
            preset: None,
        })
        .await
        .unwrap();
    let ws_tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "ws-sync".into(),
            remote_node_id: Some("origin-1".into()),
            scopes: Some(vec![
                flock_core::WORKSPACE_SEED.into(),
                flock_core::WORKSPACE_FETCH.into(),
            ]),
            preset: None,
        })
        .await
        .unwrap();

    let client = reqwest::Client::new();
    // 1. Legacy wildcard token MUST get 403 on workspace routes!
    let r_wild = client
        .post(format!(
            "{worker_url}/api/v1/federation/workspaces/proj-x/seed/manifest"
        ))
        .bearer_auth(&wildcard_tok.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_wild.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Explicit scope token gets past auth, but default-off switch MUST deny (403)!
    let r_off = client
        .post(format!(
            "{worker_url}/api/v1/federation/workspaces/proj-x/seed/manifest"
        ))
        .bearer_auth(&ws_tok.token)
        .json(&json!({
            "manifest": {
                "schema_version": 1,
                "projection_id": "proj-x",
                "revision": "rev-1",
                "tree_hash": "0".repeat(64),
                "total_files": 0,
                "total_bytes": 0,
                "entries": [],
                "created_at": 0
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_off.status(), reqwest::StatusCode::FORBIDDEN);

    // 3. Unknown RPC method MUST fail closed.
    let err = handle_federation_rpc(
        &worker,
        true,
        FederationCallerContext {
            token_id: Some("tok"),
            verified_node_id: Some("origin-1"),
            scopes: Some(&["federation".into()]),
        },
        "totally_unknown_method",
        json!({}),
    )
    .await;
    assert!(err.is_err());

    // 4. Enable projection -> wildcard still blocked by auth middleware!
    worker
        .federation
        .update_config(UpdateFederationConfigRequest {
            workspace_projection_enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let r_wild2 = client
        .post(format!(
            "{worker_url}/api/v1/federation/workspaces/proj-x/seed/manifest"
        ))
        .bearer_auth(&wildcard_tok.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_wild2.status(), reqwest::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn workspace_projection_two_hub_e2e_apply_conflict_and_gc() {
    if !in_isolated_home() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    let w_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        workspace_projection_enabled: true,
        ..Default::default()
    };
    let (worker, worker_url) = spawn_test_hub(&tmp, "worker-e2e", w_cfg, Some("wadm".into())).await;
    let w_node_id = worker.federation.config_snapshot().await.node_id;

    let o_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        ..Default::default()
    };
    let (origin, _origin_url) = spawn_test_hub(&tmp, "origin-e2e", o_cfg, Some("oadm".into())).await;
    let o_node_id = origin.federation.config_snapshot().await.node_id;

    // Mint explicit workspace token on worker bound to origin's node_id.
    let ws_tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "origin-ws".into(),
            remote_node_id: Some(o_node_id.clone()),
            scopes: Some(vec![
                flock_core::INFO.into(),
                flock_core::GOALS.into(),
                flock_core::WORKSPACE_SEED.into(),
                flock_core::WORKSPACE_FETCH.into(),
            ]),
            preset: None,
        })
        .await
        .unwrap();

    // Register worker as remote hub on origin.
    origin
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "hub-worker".into(),
            remote_node_id: Some(w_node_id),
            display_name: "Worker".into(),
            os: Some("macos".into()),
            url: worker_url,
            fallback_urls: Vec::new(),
            auth_token: ws_tok.token.clone(),
            peer_prefix: "worker".into(),
            mode: RemoteHubMode::Paired,
            enabled: true,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    // The runner can place TEMP under a checkout whose .gitignore hides .env.
    // Let the projection filter see the fixture so its own denial is exercised.
    fs::write(tmp.path().join(".ignore"), "!project/.env\n").unwrap();
    let local_ws = tmp.path().join("project");
    fs::create_dir_all(local_ws.join("src")).unwrap();
    fs::write(local_ws.join("src/a.txt"), "v1 a\n").unwrap();
    fs::write(local_ws.join("src/b.txt"), "v1 b\n").unwrap();
    fs::write(local_ws.join(".env"), "TOP_SECRET=nope").unwrap();

    let preview = preview_local_workspace(&origin, local_ws.to_str().unwrap(), Some("proj-e2e"))
        .await
        .unwrap();
    assert_eq!(preview.total_files, 2);
    assert!(preview.denied_count >= 1);
    assert!(preview.requires_confirmation);

    // Unconfirmed initial seed returns confirmation prompt without transferring.
    let unconfirmed = seed_projection_to_remote(
        &origin,
        SeedProjectionRequest {
            workspace_path: local_ws.to_str().unwrap().into(),
            peer_hub_id: "hub-worker".into(),
            projection_id: Some("proj-e2e".into()),
            confirmed: false,
            init_git_baseline: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        unconfirmed.get("requires_confirmation").and_then(Value::as_bool),
        Some(true)
    );

    // Confirmed seed pushes full archive & materializes sandbox on worker.
    let seeded = seed_projection_to_remote(
        &origin,
        SeedProjectionRequest {
            workspace_path: local_ws.to_str().unwrap().into(),
            peer_hub_id: "hub-worker".into(),
            projection_id: Some("proj-e2e".into()),
            confirmed: true,
            init_git_baseline: true,
        },
    )
    .await
    .unwrap();
    // Note: in this single-process test both hubs share FLOCK_HOME so the worker already sees
    // the local content-addressed blobs (proving zero-byte dedup!).
    assert_eq!(seeded.get("ok").and_then(Value::as_bool), Some(true));

    let worker_rec = worker.store.get_workspace_projection("proj-e2e").unwrap().unwrap();
    assert_eq!(worker_rec.role, ProjectionRole::Worker);
    let sb = std::path::PathBuf::from(worker_rec.sandbox_path.unwrap());
    assert!(sb.join("src/a.txt").is_file());
    assert!(!sb.join(".env").exists());

    // Simulate remote agent editing a.txt, deleting b.txt, adding c.txt.
    fs::write(sb.join("src/a.txt"), "v2 from worker\n").unwrap();
    fs::remove_file(sb.join("src/b.txt")).unwrap();
    fs::write(sb.join("src/c.txt"), "new from worker\n").unwrap();

    // Pull candidate diff back to origin & auto-apply (conflict-free -> succeeds with backup).
    let (_, cand) = pull_candidate_for_projection(&origin, "proj-e2e")
        .await
        .unwrap();
    assert!(cand.diff.added.contains(&"src/c.txt".to_string()));
    assert!(cand.diff.modified.contains(&"src/a.txt".to_string()));
    assert!(cand.diff.deleted.contains(&"src/b.txt".to_string()));

    let applied = apply_origin_candidate(&origin, "proj-e2e").unwrap();
    assert!(applied.applied);
    assert!(applied.backup_dir.is_some());
    assert_eq!(fs::read_to_string(local_ws.join("src/a.txt")).unwrap(), "v2 from worker\n");
    assert!(!local_ws.join("src/b.txt").exists());
    assert_eq!(fs::read_to_string(local_ws.join("src/c.txt")).unwrap(), "new from worker\n");

    // Verify storage summary exposes real path and byte size, and DELETE removes sandbox cleanly.
    let storage = build_storage_summary(&worker).unwrap();
    assert!(storage.total_bytes > 0);
    let item = storage
        .items
        .iter()
        .find(|i| i.projection_id == "proj-e2e")
        .unwrap();
    assert!(item.path_exists);
    assert!(item.size_bytes > 0);

    let gc = delete_projection_and_gc(&worker, "proj-e2e").unwrap();
    assert_eq!(gc.deleted_sandboxes.len(), 1);
    assert!(!sb.exists());
}

#[tokio::test]
async fn workspace_projection_mixed_conflict_halts_batch_and_goal_verify_runs_on_new_code() {
    if !in_isolated_home() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    let w_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        workspace_projection_enabled: true,
        ..Default::default()
    };
    let (worker, worker_url) = spawn_test_hub(&tmp, "worker-goal", w_cfg, Some("wadm".into())).await;
    let w_node_id = worker.federation.config_snapshot().await.node_id;

    let o_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        projection_auto_apply: true,
        ..Default::default()
    };
    let (origin, _origin_url) =
        spawn_test_hub(&tmp, "origin-goal", o_cfg, Some("oadm".into())).await;
    let o_node_id = origin.federation.config_snapshot().await.node_id;

    let ws_tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "origin-ws-goal".into(),
            remote_node_id: Some(o_node_id.clone()),
            scopes: Some(vec![
                flock_core::INFO.into(),
                flock_core::WORKSPACE_SEED.into(),
                flock_core::WORKSPACE_FETCH.into(),
            ]),
            preset: None,
        })
        .await
        .unwrap();

    origin
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "hub-worker-goal".into(),
            remote_node_id: Some(w_node_id),
            display_name: "Worker Goal".into(),
            os: Some("macos".into()),
            url: worker_url,
            fallback_urls: Vec::new(),
            auth_token: ws_tok.token,
            peer_prefix: "wg".into(),
            mode: RemoteHubMode::Paired,
            enabled: true,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    let local_ws = tmp.path().join("goal-proj");
    fs::create_dir_all(&local_ws).unwrap();
    fs::write(local_ws.join("alpha.txt"), "base-alpha\n").unwrap();
    fs::write(local_ws.join("beta.txt"), "base-beta\n").unwrap();

    let seed = seed_projection_to_remote(
        &origin,
        SeedProjectionRequest {
            workspace_path: local_ws.to_str().unwrap().into(),
            peer_hub_id: "hub-worker-goal".into(),
            projection_id: Some("proj-goal".into()),
            confirmed: true,
            init_git_baseline: false,
        },
    )
    .await
    .unwrap();
    let base_rev = seed["revision"].as_str().unwrap().to_string();

    let worker_rec = worker
        .store
        .get_workspace_projection("proj-goal")
        .unwrap()
        .unwrap();
    let sb = std::path::PathBuf::from(worker_rec.sandbox_path.unwrap());
    // Remote edits BOTH alpha and beta.
    fs::write(sb.join("alpha.txt"), "remote-alpha\n").unwrap();
    fs::write(sb.join("beta.txt"), "remote-beta\n").unwrap();

    // Local conflicts on beta -> whole batch MUST halt without touching alpha!
    fs::write(local_ws.join("beta.txt"), "local-conflict-beta\n").unwrap();
    let _ = pull_candidate_for_projection(&origin, "proj-goal")
        .await
        .unwrap();
    let res = apply_origin_candidate(&origin, "proj-goal").unwrap();
    assert!(!res.applied);
    assert_eq!(res.conflicts.len(), 1);
    assert_eq!(res.conflicts[0].path, "beta.txt");
    assert_eq!(
        fs::read_to_string(local_ws.join("alpha.txt")).unwrap(),
        "base-alpha\n"
    );

    // Resolve beta back to base, then simulate remote Goal task reporting Done.
    fs::write(local_ws.join("beta.txt"), "base-beta\n").unwrap();
    let now = flock_core::now_unix_ms();
    let room = flock_core::Room {
        id: "room-goal-proj-1".into(),
        title: "Goal Proj Test".into(),
        archived: false,
        goal_id: Some("goal-proj-1".into()),
        cloud_opt_in_peers: Vec::new(),
        members: Vec::new(),
        default_cwd: None,
        worktree_id: None,
        peer_sessions: std::collections::HashMap::new(),
        created_at: now,
        updated_at: now,
        peer_models: std::collections::HashMap::new(),
        summary: None,
        summary_rev: 0,
        authority_hub_id: None,
        authority_epoch: 0,
    };
    let goal = flock_core::Goal {
        id: "goal-proj-1".into(),
        title: "Projection Goal".into(),
        description: "Verify remote write + local verify".into(),
        acceptance: None,
        workspace_path: local_ws.to_str().unwrap().into(),
        canonical_workspace: local_ws.to_str().unwrap().into(),
        origin_peer: "human".into(),
        origin_session: None,
        room_id: room.id.clone(),
        status: flock_core::GoalStatus::Active,
        callback_mode: flock_core::GoalCallbackMode::Notify,
        lease_timeout_secs: 120,
        parent_goal_id: None,
        parent_task_id: None,
        root_goal_id: None,
        depth: 0,
        created_at: now,
        updated_at: now,
    };
    let task = flock_core::GoalTask {
        loop_state: None,
        id: "gtask-proj-1".into(),
        goal_id: goal.id.clone(),
        key: "code".into(),
        title: "Edit files remotely".into(),
        instruction: "edit".into(),
        assignee_peer: "wg:codex".into(),
        blocked_by: Vec::new(),
        workspace_path: Some(local_ws.to_str().unwrap().into()),
        projection: Some(flock_core::ProjectionRef {
            projection_id: "proj-goal".into(),
            base_revision: base_rev,
        }),
        lock_key: None,
        blocked_by_lock_holder: None,
        #[cfg(windows)]
        verify_cmd: Some(
            "findstr /L remote-alpha alpha.txt && findstr /L remote-beta beta.txt".into(),
        ),
        #[cfg(not(windows))]
        verify_cmd: Some("grep -q 'remote-alpha' alpha.txt && grep -q 'remote-beta' beta.txt".into()),
        model: None,
        status: flock_core::GoalTaskStatus::Running,
        completion_source: None,
        approved_by: Some("human".into()),
        summary: None,
        question: None,
        pending_answer: None,
        verify_output: None,
        worker_session_id: None,
        dispatch_message_id: None,
        delivery_id: None,
        attempt: 1,
        retry_count: 0,
        started_at: Some(now),
        lease_expires_at: Some(now + 120_000),
        created_at: now,
        updated_at: now,
    };
    origin
        .store
        .create_goal_with_tasks(&room, &goal, &[task], &flock_core::GoalEvent {
            id: "gevt-init".into(),
            goal_id: goal.id.clone(),
            task_id: None,
            kind: "created".into(),
            detail: "init".into(),
            created_at: now,
        })
        .unwrap();

    flock_hub::goal::handle_remote_task_report(
        &origin,
        "gtask-proj-1",
        flock_core::GoalTaskStatus::Done,
        Some("done remotely".into()),
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let updated = origin.store.get_goal_task("gtask-proj-1").unwrap().unwrap();
    assert_eq!(updated.status, flock_core::GoalTaskStatus::Done);
    assert_eq!(
        updated.completion_source.as_deref(),
        Some("verified_local_projection")
    );
    assert_eq!(
        fs::read_to_string(local_ws.join("alpha.txt")).unwrap(),
        "remote-alpha\n"
    );
}

#[tokio::test]
async fn needs_review_approve_applies_verifies_and_remote_verify_fail_pulls_diff() {
    if !in_isolated_home() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    let w_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        workspace_projection_enabled: true,
        ..Default::default()
    };
    let (worker, worker_url) = spawn_test_hub(&tmp, "worker-nr", w_cfg, Some("wadm".into())).await;
    let w_node_id = worker.federation.config_snapshot().await.node_id;

    let o_cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        projection_auto_apply: false,
        ..Default::default()
    };
    let (origin, _origin_url) = spawn_test_hub(&tmp, "origin-nr", o_cfg, Some("oadm".into())).await;
    let o_node_id = origin.federation.config_snapshot().await.node_id;

    let ws_tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "origin-ws-nr".into(),
            remote_node_id: Some(o_node_id.clone()),
            scopes: Some(vec![
                flock_core::INFO.into(),
                flock_core::WORKSPACE_SEED.into(),
                flock_core::WORKSPACE_FETCH.into(),
            ]),
            preset: None,
        })
        .await
        .unwrap();

    origin
        .store
        .upsert_remote_hub(&RemoteHubRecord {
            id: "hub-worker-nr".into(),
            remote_node_id: Some(w_node_id),
            display_name: "Worker NR".into(),
            os: Some("macos".into()),
            url: worker_url,
            fallback_urls: Vec::new(),
            auth_token: ws_tok.token,
            peer_prefix: "wnr".into(),
            mode: RemoteHubMode::Paired,
            enabled: true,
            auto_sync_peers: false,
            exposed_remote_peers: None,
            last_seen_at: None,
            last_error: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    let local_ws = tmp.path().join("nr-proj");
    fs::create_dir_all(&local_ws).unwrap();
    fs::write(local_ws.join("out.txt"), "base\n").unwrap();

    let seed = seed_projection_to_remote(
        &origin,
        SeedProjectionRequest {
            workspace_path: local_ws.to_str().unwrap().into(),
            peer_hub_id: "hub-worker-nr".into(),
            projection_id: Some("proj-nr".into()),
            confirmed: true,
            init_git_baseline: false,
        },
    )
    .await
    .unwrap();
    let base_rev = seed["revision"].as_str().unwrap().to_string();

    let sb = std::path::PathBuf::from(
        worker
            .store
            .get_workspace_projection("proj-nr")
            .unwrap()
            .unwrap()
            .sandbox_path
            .unwrap(),
    );
    fs::write(sb.join("out.txt"), "updated-by-worker\n").unwrap();

    let now = flock_core::now_unix_ms();
    let room = flock_core::Room {
        id: "room-nr-1".into(),
        title: "NR Test".into(),
        archived: false,
        goal_id: Some("goal-nr-1".into()),
        cloud_opt_in_peers: Vec::new(),
        members: Vec::new(),
        default_cwd: None,
        worktree_id: None,
        peer_sessions: std::collections::HashMap::new(),
        created_at: now,
        updated_at: now,
        peer_models: std::collections::HashMap::new(),
        summary: None,
        summary_rev: 0,
        authority_hub_id: None,
        authority_epoch: 0,
    };
    let goal = flock_core::Goal {
        id: "goal-nr-1".into(),
        title: "NR Goal".into(),
        description: "Verify remote fail pull & manual approve".into(),
        acceptance: None,
        workspace_path: local_ws.to_str().unwrap().into(),
        canonical_workspace: local_ws.to_str().unwrap().into(),
        origin_peer: "human".into(),
        origin_session: None,
        room_id: room.id.clone(),
        status: flock_core::GoalStatus::Active,
        callback_mode: flock_core::GoalCallbackMode::Notify,
        lease_timeout_secs: 120,
        parent_goal_id: None,
        parent_task_id: None,
        root_goal_id: None,
        depth: 0,
        created_at: now,
        updated_at: now,
    };
    let task = flock_core::GoalTask {
        loop_state: None,
        id: "gtask-nr-1".into(),
        goal_id: goal.id.clone(),
        key: "impl".into(),
        title: "Impl".into(),
        instruction: "edit".into(),
        assignee_peer: "wnr:codex".into(),
        blocked_by: Vec::new(),
        workspace_path: Some(local_ws.to_str().unwrap().into()),
        projection: Some(flock_core::ProjectionRef {
            projection_id: "proj-nr".into(),
            base_revision: base_rev,
        }),
        lock_key: None,
        blocked_by_lock_holder: None,
        #[cfg(windows)]
        verify_cmd: Some("findstr /L updated-by-worker out.txt".into()),
        #[cfg(not(windows))]
        verify_cmd: Some("grep -q 'updated-by-worker' out.txt".into()),
        model: None,
        status: flock_core::GoalTaskStatus::Running,
        completion_source: None,
        approved_by: Some("human".into()),
        summary: None,
        question: None,
        pending_answer: None,
        verify_output: None,
        worker_session_id: None,
        dispatch_message_id: None,
        delivery_id: None,
        attempt: 1,
        retry_count: 0,
        started_at: Some(now),
        lease_expires_at: Some(now + 120_000),
        created_at: now,
        updated_at: now,
    };
    origin
        .store
        .create_goal_with_tasks(
            &room,
            &goal,
            &[task],
            &flock_core::GoalEvent {
                id: "gevt-nr-init".into(),
                goal_id: goal.id.clone(),
                task_id: None,
                kind: "created".into(),
                detail: "init".into(),
                created_at: now,
            },
        )
        .unwrap();

    // 1. Remote verify failure (NeedsReview) MUST pull candidate diff WITHOUT auto-applying.
    flock_hub::goal::handle_remote_task_report(
        &origin,
        "gtask-nr-1",
        flock_core::GoalTaskStatus::NeedsReview,
        Some("remote verify failed".into()),
        None,
        Some("exit=1".into()),
        None,
    )
    .await
    .unwrap();
    let t_after_fail = origin.store.get_goal_task("gtask-nr-1").unwrap().unwrap();
    assert_eq!(t_after_fail.status, flock_core::GoalTaskStatus::NeedsReview);
    let proj_after_fail = origin.store.get_workspace_projection("proj-nr").unwrap().unwrap();
    assert!(proj_after_fail.candidate_manifest_json.is_some());
    assert_eq!(fs::read_to_string(local_ws.join("out.txt")).unwrap(), "base\n");

    // 2. While local file conflicts, manual approve MUST reject without overwriting.
    fs::write(local_ws.join("out.txt"), "local-conflict\n").unwrap();
    let err_conflict = flock_hub::goal::handle_goal_control(
        &origin,
        &flock_hub::goal::CallerIdentity::Human,
        "goal-nr-1",
        flock_core::GoalControlRequest {
            action: "approve".into(),
            task_id: Some("gtask-nr-1".into()),
            text: None,
            from_peer: None,
        },
    )
    .await;
    assert!(err_conflict.is_err());
    assert_eq!(
        fs::read_to_string(local_ws.join("out.txt")).unwrap(),
        "local-conflict\n"
    );

    // 3. Resolve conflict -> manual approve auto-applies AND executes local verify_cmd on updated code!
    fs::write(local_ws.join("out.txt"), "base\n").unwrap();
    let approved = flock_hub::goal::handle_goal_control(
        &origin,
        &flock_hub::goal::CallerIdentity::Human,
        "goal-nr-1",
        flock_core::GoalControlRequest {
            action: "approve".into(),
            task_id: Some("gtask-nr-1".into()),
            text: None,
            from_peer: None,
        },
    )
    .await
    .unwrap();
    let done_task = approved.tasks.iter().find(|t| t.id == "gtask-nr-1").unwrap();
    assert_eq!(done_task.status, flock_core::GoalTaskStatus::Done);
    assert_eq!(
        done_task.completion_source.as_deref(),
        Some("verified_local_projection")
    );
    assert_eq!(
        fs::read_to_string(local_ws.join("out.txt")).unwrap(),
        "updated-by-worker\n"
    );
}

#[tokio::test]
async fn token_revocation_purges_chunks_candidate_cache_works_and_http_peer_routes_split() {
    if !in_isolated_home() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    let cfg = FederationConfig {
        enabled: true,
        listen_mode: FederationListenMode::LoopbackOnly,
        workspace_projection_enabled: true,
        ..Default::default()
    };
    let (worker, worker_url) = spawn_test_hub(&tmp, "worker-rev", cfg, Some("wadm".into())).await;

    // 1. Verify peer token vs admin token route split on /api/v1/workspaces/*.
    let client = reqwest::Client::new();
    let peer_list = client
        .get(format!("{worker_url}/api/v1/workspaces/projections"))
        .bearer_auth("peer-worker-rev")
        .send()
        .await
        .unwrap();
    assert_eq!(peer_list.status(), reqwest::StatusCode::OK);

    let ws_dir = tmp.path().join("preview-src");
    fs::create_dir_all(&ws_dir).unwrap();
    let big_content = vec![b'x'; 2 * 1024 * 1024]; // compressible -> still exercises chunk RPC path
    let mut pseudo_random = vec![0u8; 700 * 1024];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    for b in &mut pseudo_random {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *b = (seed >> 33) as u8;
    }
    fs::write(ws_dir.join("bin.dat"), &pseudo_random).unwrap();
    fs::write(ws_dir.join("pad.txt"), &big_content).unwrap();

    let peer_preview = client
        .post(format!("{worker_url}/api/v1/workspaces/projections/preview"))
        .bearer_auth("peer-worker-rev")
        .json(&json!({ "workspace_path": ws_dir.to_str().unwrap() }))
        .send()
        .await
        .unwrap();
    assert_eq!(peer_preview.status(), reqwest::StatusCode::OK);

    let peer_apply = client
        .post(format!("{worker_url}/api/v1/workspaces/projections/proj-missing/apply"))
        .bearer_auth("peer-worker-rev")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(peer_apply.status(), reqwest::StatusCode::FORBIDDEN);

    let peer_del = client
        .delete(format!("{worker_url}/api/v1/workspaces/projections/proj-missing"))
        .bearer_auth("peer-worker-rev")
        .send()
        .await
        .unwrap();
    assert_eq!(peer_del.status(), reqwest::StatusCode::FORBIDDEN);

    let admin_del = client
        .delete(format!("{worker_url}/api/v1/workspaces/projections/proj-missing"))
        .bearer_auth("wadm")
        .send()
        .await
        .unwrap();
    assert_eq!(admin_del.status(), reqwest::StatusCode::OK);
    let del_body: Value = admin_del.json().await.unwrap();
    assert_eq!(
        del_body["deleted_sandboxes"].as_array().map(|a| a.len()),
        Some(0)
    );

    // 2. Multi-chunk candidate download works via CandidateZstdCache.
    let tok = worker
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "chunk-tok".into(),
            remote_node_id: Some("origin-rev".into()),
            scopes: Some(vec![
                flock_core::WORKSPACE_SEED.into(),
                flock_core::WORKSPACE_FETCH.into(),
            ]),
            preset: None,
        })
        .await
        .unwrap();
    let scopes = vec![
        flock_core::WORKSPACE_SEED.into(),
        flock_core::WORKSPACE_FETCH.into(),
    ];
    let caller = FederationCallerContext {
        token_id: Some(&tok.summary.id),
        verified_node_id: Some("origin-rev"),
        scopes: Some(&scopes),
    };
    let scan = flock_sync::scan_workspace(&ws_dir, "proj-chunk", None, &flock_sync::ScanLimits::default())
        .unwrap();
    let bs = flock_sync::BlobStore::new(flock_core::projection_blobs_dir());
    bs.ensure_root().unwrap();
    let (bin_hash, _) = bs.ingest_file(&ws_dir.join("bin.dat")).unwrap();

    // Stage manifest and serve multi-chunk candidate download via RPC.
    let _ = handle_federation_rpc(
        &worker,
        true,
        caller,
        "workspace_seed_manifest",
        json!({
            "projection_id": "proj-chunk",
            "manifest": scan.manifest,
        }),
    )
    .await
    .unwrap();

    let c1 = handle_federation_rpc(
        &worker,
        true,
        caller,
        "workspace_candidate_blob_chunk",
        json!({
            "projection_id": "proj-chunk",
            "blake3": bin_hash,
            "offset": 0,
        }),
    )
    .await
    .unwrap();
    assert_eq!(c1["done"], Value::Bool(false));
    let next = c1["next_offset"].as_u64().unwrap();
    assert!(next > 0);

    let c2 = handle_federation_rpc(
        &worker,
        true,
        caller,
        "workspace_candidate_blob_chunk",
        json!({
            "projection_id": "proj-chunk",
            "blake3": bin_hash,
            "offset": next,
        }),
    )
    .await
    .unwrap();
    assert_eq!(c2["done"], Value::Bool(true));

    // 3. Stage partial upload chunk, revoke token -> subsequent chunk MUST be rejected as revoked!
    let _ = handle_federation_rpc(
        &worker,
        true,
        caller,
        "workspace_seed_blob_chunk",
        json!({
            "projection_id": "proj-chunk",
            "blake3": bin_hash,
            "index": 0,
            "total": 2,
            "data_b64": "AAAA",
        }),
    )
    .await
    .unwrap();

    assert!(worker.federation.revoke_inbound_token(&tok.summary.id).await.unwrap());
    let after_revoke = handle_federation_rpc(
        &worker,
        true,
        caller,
        "workspace_seed_blob_chunk",
        json!({
            "projection_id": "proj-chunk",
            "blake3": bin_hash,
            "index": 1,
            "total": 2,
            "data_b64": "BBBB",
        }),
    )
    .await;
    assert!(after_revoke.is_err());

    let err_unknown = flock_hub::federation::rpc_method_required_scope("no_such_rpc");
    assert_eq!(err_unknown, flock_hub::federation::RpcMethodScope::Unknown);
}
