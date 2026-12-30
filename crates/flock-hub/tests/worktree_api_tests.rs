use axum::{
    Router,
    extract::Extension,
    routing::{get as route_get, post as route_post},
};
use flock_core::{
    CreateWorktreeRequest, WorktreeMergeRequest, WorktreeStatusView, strip_windows_verbatim_prefix,
};
use flock_hub::{HubState, auth::AuthRole, build_router, worktrees};
use flock_store::FlockStore;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    future::IntoFuture,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

struct TestServer {
    client: Client,
    base_url: String,
    task: JoinHandle<Result<(), std::io::Error>>,
    bearer: Option<String>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(state: Arc<HubState>) -> TestServer {
    server_with_role(state, AuthRole::Peer).await
}

async fn server_with_role(state: Arc<HubState>, role: AuthRole) -> TestServer {
    module_fixture::enable(&state, flock_core::ModuleId::Worktree).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/worktrees",
            route_get(worktrees::list_worktrees_route).post(worktrees::create_worktree_route),
        )
        .route("/worktrees/gc", route_post(worktrees::gc_worktrees_route))
        .route(
            "/worktrees/{id_or_name}",
            route_get(worktrees::get_worktree_route).delete(worktrees::delete_worktree_route),
        )
        .route(
            "/worktrees/{id_or_name}/merge",
            route_post(worktrees::merge_worktree_route),
        )
        .layer(Extension(role))
        .with_state(state);
    let task = tokio::spawn(axum::serve(listener, app).into_future());
    TestServer {
        client: Client::new(),
        base_url: format!("http://{addr}"),
        task,
        bearer: None,
    }
}

async fn build_router_server(state: Arc<HubState>, token: &str) -> TestServer {
    module_fixture::enable(&state, flock_core::ModuleId::Worktree).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let task = tokio::spawn(axum::serve(listener, app).into_future());
    TestServer {
        client: Client::new(),
        base_url: format!("http://{addr}"),
        task,
        bearer: Some(token.to_string()),
    }
}

async fn http(
    server: &TestServer,
    method: Method,
    path: &str,
    query: Vec<(&str, String)>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = server
        .client
        .request(method, format!("{}{}", server.base_url, path))
        .query(&query);
    if let Some(token) = &server.bearer {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

async fn get(server: &TestServer, path: &str, query: Vec<(&str, String)>) -> (StatusCode, Value) {
    http(server, Method::GET, path, query, None).await
}

async fn post_json(
    server: &TestServer,
    path: &str,
    query: Vec<(&str, String)>,
    body: Value,
) -> (StatusCode, Value) {
    http(server, Method::POST, path, query, Some(body)).await
}

async fn delete(
    server: &TestServer,
    path: &str,
    query: Vec<(&str, String)>,
) -> (StatusCode, Value) {
    http(server, Method::DELETE, path, query, None).await
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_output(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn branch_exists(dir: &Path, branch: &str) -> bool {
    Command::new("git")
        .current_dir(dir)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()
        .unwrap()
        .success()
}

fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) {
    fs::write(dir.join(name), contents).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-m", message]);
}

fn repo() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    git(
        dir.path(),
        &["config", "user.email", "tests@example.invalid"],
    );
    git(dir.path(), &["config", "user.name", "Flock Tests"]);
    fs::write(dir.path().join("README.md"), "base\n").unwrap();
    git(dir.path(), &["add", "README.md"]);
    git(dir.path(), &["commit", "-m", "base"]);
    dir
}

fn create_request(root: &Path, name: &str, room_id: Option<&str>) -> Value {
    json!(CreateWorktreeRequest {
        repo_root: root.to_string_lossy().into_owned(),
        name: name.to_string(),
        branch: None,
        base_ref: None,
        path: None,
        sparse_paths: vec![],
        artifact_mode: None,
        no_artifacts: true,
        ttl_secs: Some(3600),
        room_id: room_id.map(str::to_owned),
        goal_id: Some("goal-1".to_string()),
        session_id: Some("session-1".to_string()),
    })
}

async fn create_worktree(server: &TestServer, root: &Path, name: &str) -> Value {
    let (status, value) = post_json(
        server,
        "/worktrees",
        Vec::new(),
        create_request(root, name, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    value
}

#[tokio::test]
async fn create_list_get_and_filter_worktrees_over_http() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;

    let (status, created) = post_json(
        &server,
        "/worktrees",
        Vec::new(),
        create_request(repo.path(), "alpha", Some("room-1")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let view: WorktreeStatusView = serde_json::from_value(created.clone()).unwrap();
    assert!(view.exists);
    assert_eq!(view.record.name, "alpha");
    assert_eq!(view.record.room_id.as_deref(), Some("room-1"));
    assert_eq!(
        state
            .store
            .get_worktree(&view.record.id)
            .unwrap()
            .unwrap()
            .name,
        "alpha"
    );

    let canonical_repo_root = PathBuf::from(strip_windows_verbatim_prefix(
        &repo.path().canonicalize().unwrap().to_string_lossy(),
    ));
    let (status, listed) = get(
        &server,
        "/worktrees",
        vec![
            (
                "repo_root",
                canonical_repo_root.to_string_lossy().into_owned(),
            ),
            ("room_id", "room-1".to_string()),
            ("goal_id", "goal-1".to_string()),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["worktrees"].as_array().unwrap().len(), 1);
    assert_eq!(listed["worktrees"][0]["record"]["id"], view.record.id);

    let (status, fetched) = get(
        &server,
        &format!("/worktrees/{}", view.record.id),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["record"]["name"], "alpha");

    let (status, by_name) = get(&server, "/worktrees/alpha", Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_name["record"]["id"], view.record.id);
}

#[tokio::test]
async fn list_keeps_filtered_store_order_when_one_checkout_changes_branch() {
    let repo = repo();
    let checkouts = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    for name in ["dirty", "switched", "clean", "excluded"] {
        let room = (name != "excluded").then_some("selected");
        let mut request = create_request(repo.path(), name, room);
        request["path"] = json!(checkouts.path().join(name));
        let (status, _) = post_json(&server, "/worktrees", vec![], request).await;
        assert_eq!(status, StatusCode::OK);
    }
    fs::write(checkouts.path().join("dirty/README.md"), "local edits").unwrap();
    git(
        &checkouts.path().join("switched"),
        &["switch", "-c", "other"],
    );
    let expected = state
        .store
        .list_worktrees(None, Some("selected"), None)
        .unwrap();
    let refresh = || get(&server, "/worktrees", vec![("room_id", "selected".into())]);
    let (first, second) = tokio::join!(refresh(), refresh());
    for (status, body) in [first, second] {
        assert_eq!(status, StatusCode::OK);
        let views = body["worktrees"].as_array().unwrap();
        assert_eq!(views.len(), 3);
        assert_eq!(views.len(), expected.len());
        for (view, record) in views.iter().zip(&expected) {
            assert_eq!(view["record"]["id"], record.id);
            assert_ne!(record.name, "excluded");
            assert_eq!(view["exists"], record.name != "switched");
            assert_eq!(view["dirty"], record.name == "dirty");
        }
    }
    fs::write(checkouts.path().join("clean/new.txt"), "new").unwrap();
    let (status, body) = refresh().await;
    assert_eq!(status, StatusCode::OK);
    let clean = expected.iter().position(|r| r.name == "clean").unwrap();
    assert_eq!(body["worktrees"][clean]["dirty"], true);
}

#[tokio::test]
async fn federation_worktree_routes_are_rejected() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let peer_server = server(state.clone()).await;
    let created = create_worktree(&peer_server, repo.path(), "federation-guard").await;
    let id = created["record"]["id"].as_str().unwrap();
    let federation_server = server_with_role(state, AuthRole::Federation).await;

    let (status, _) = post_json(
        &federation_server,
        "/worktrees",
        Vec::new(),
        create_request(repo.path(), "should-fail", None),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = get(&federation_server, "/worktrees", Vec::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get(&federation_server, &format!("/worktrees/{id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post_json(
        &federation_server,
        &format!("/worktrees/{id}/merge"),
        Vec::new(),
        json!(WorktreeMergeRequest {
            into_branch: None,
            ff_only: true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = delete(&federation_server, &format!("/worktrees/{id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post_json(
        &federation_server,
        "/worktrees/gc",
        Vec::new(),
        json!({"dry_run": true}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn explicit_blank_repo_root_is_rejected_for_filters_and_lookup() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let created = create_worktree(&server, repo.path(), "blank-root-lookup").await;
    let id = created["record"]["id"].as_str().unwrap();

    let (status, _) = get(
        &server,
        "/worktrees",
        vec![("repo_root", "   ".to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = get(
        &server,
        "/worktrees/missing",
        vec![("repo_root", "".to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    for repo_root in ["", "   "] {
        let mut request = create_request(repo.path(), "blank-root-create", None);
        request["repo_root"] = json!(repo_root);
        let (status, _) = post_json(&server, "/worktrees", Vec::new(), request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "repo_root={repo_root:?}");
    }

    let (status, _) = get(
        &server,
        &format!("/worktrees/{id}"),
        vec![("repo_root", "".to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = post_json(
        &server,
        "/worktrees/gc",
        Vec::new(),
        json!({"repo_root": "   ", "dry_run": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn peer_token_can_use_all_worktree_http_operations_through_build_router() {
    let repo = repo();
    let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
    let state_mut = Arc::get_mut(&mut state).unwrap();
    state_mut.auth_token = Some("peer-test-token".to_string());
    state_mut.admin_token = Some("admin-test-token".to_string());
    let server = build_router_server(state, "peer-test-token").await;

    let (status, created) = post_json(
        &server,
        "/api/v1/worktrees",
        Vec::new(),
        create_request(repo.path(), "router-peer", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["record"]["id"].as_str().unwrap();

    let (status, listed) = get(
        &server,
        "/api/v1/worktrees",
        vec![(
            "repo_root",
            strip_windows_verbatim_prefix(&repo.path().canonicalize().unwrap().to_string_lossy()),
        )],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["worktrees"].as_array().unwrap().len(), 1);

    let (status, merged) = post_json(
        &server,
        &format!("/api/v1/worktrees/{id}/merge"),
        Vec::new(),
        json!(WorktreeMergeRequest {
            into_branch: None,
            ff_only: true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(merged["id"], id);

    let (status, deleted) = delete(&server, &format!("/api/v1/worktrees/{id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["id"], id);

    let (status, gc) = post_json(
        &server,
        "/api/v1/worktrees/gc",
        Vec::new(),
        json!({"dry_run": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gc["dry_run"], true);
}

#[tokio::test]
async fn create_worktree_maps_fields_and_db_record() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    module_fixture::enable(&state, flock_core::ModuleId::Worktree).await;
    let req = CreateWorktreeRequest {
        repo_root: repo.path().to_string_lossy().into_owned(),
        name: "mapped".into(),
        branch: Some("feature/mapped".into()),
        base_ref: Some("main".into()),
        path: None,
        sparse_paths: vec!["README.md".into()],
        artifact_mode: Some(flock_core::WorktreeArtifactMode::Skip),
        no_artifacts: true,
        ttl_secs: Some(17),
        room_id: Some("room-map".into()),
        goal_id: Some("goal-map".into()),
        session_id: Some("session-map".into()),
    };
    let view = worktrees::create_worktree_for_repo(&state, req)
        .await
        .unwrap();
    let record = state.store.get_worktree(&view.record.id).unwrap().unwrap();
    assert_eq!(record.name, "mapped");
    assert_eq!(record.branch, "feature/mapped");
    assert_eq!(record.base_ref, "main");
    assert_eq!(record.sparse_paths, vec!["README.md"]);
    assert_eq!(record.room_id.as_deref(), Some("room-map"));
    assert_eq!(record.goal_id.as_deref(), Some("goal-map"));
    assert_eq!(record.session_id.as_deref(), Some("session-map"));
    assert_eq!(record.ttl_secs, Some(17));
    assert!(Path::new(&record.path).is_dir());
}

#[tokio::test]
async fn get_by_name_reports_ambiguity_missing_and_repo_root_disambiguates() {
    let repo_a = repo();
    let repo_b = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state).await;
    let first = create_worktree(&server, repo_a.path(), "same").await;
    let second = create_worktree(&server, repo_b.path(), "same").await;

    let (status, value) = get(&server, "/worktrees/same", Vec::new()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(value["error"].as_str().unwrap().contains("ambiguous"));

    let (status, value) = get(
        &server,
        "/worktrees/same",
        vec![("repo_root", repo_a.path().to_string_lossy().into_owned())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["record"]["id"], first["record"]["id"]);

    let (status, value) = get(
        &server,
        "/worktrees/same",
        vec![("repo_root", repo_b.path().to_string_lossy().into_owned())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["record"]["id"], second["record"]["id"]);

    let (status, value) = get(&server, "/worktrees/missing", Vec::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("unknown worktree")
    );
}

#[tokio::test]
async fn merge_defaults_to_base_ref_and_enforces_ff_only() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state).await;
    let created = create_worktree(&server, repo.path(), "merge").await;
    let id = created["record"]["id"].as_str().unwrap();
    let worktree_path = PathBuf::from(created["record"]["path"].as_str().unwrap());
    commit_file(&worktree_path, "feature.txt", "feature\n", "feature commit");

    let (status, merged) = post_json(
        &server,
        &format!("/worktrees/{id}/merge"),
        Vec::new(),
        json!(WorktreeMergeRequest {
            into_branch: None,
            ff_only: true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(merged["into_branch"], "main");
    assert_eq!(merged["merged"], true);
    let main_head = git_output(repo.path(), &["rev-parse", "main"]);
    assert_eq!(merged["head_oid"].as_str(), Some(main_head.as_str()));

    let diverged = create_worktree(&server, repo.path(), "diverged").await;
    let diverged_id = diverged["record"]["id"].as_str().unwrap();
    let diverged_path = PathBuf::from(diverged["record"]["path"].as_str().unwrap());
    commit_file(&diverged_path, "branch.txt", "branch\n", "branch commit");
    commit_file(repo.path(), "primary.txt", "primary\n", "primary commit");

    let (status, failure) = post_json(
        &server,
        &format!("/worktrees/{diverged_id}/merge"),
        Vec::new(),
        json!(WorktreeMergeRequest {
            into_branch: None,
            ff_only: true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(failure["error"].as_str().is_some());
}

#[tokio::test]
async fn delete_clean_unmerged_returns_conflict_status_flags() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state).await;
    let created = create_worktree(&server, repo.path(), "unmerged").await;
    let id = created["record"]["id"].as_str().unwrap();
    let path = PathBuf::from(created["record"]["path"].as_str().unwrap());
    commit_file(&path, "unmerged.txt", "unmerged\n", "unmerged commit");

    let (status, conflict) = delete(&server, &format!("/worktrees/{id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["dirty"], false);
    assert_eq!(conflict["is_merged"], false);
}

#[tokio::test]
async fn delete_keep_branch_controls_git_branch_removal() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state).await;

    let keep = create_worktree(&server, repo.path(), "keep").await;
    let keep_id = keep["record"]["id"].as_str().unwrap();
    let (status, removed) = delete(
        &server,
        &format!("/worktrees/{keep_id}"),
        vec![("keep_branch", "true".to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["branch_deleted"], false);
    assert!(branch_exists(repo.path(), "flock/keep"));

    let drop = create_worktree(&server, repo.path(), "drop").await;
    let drop_id = drop["record"]["id"].as_str().unwrap();
    let (status, removed) = delete(&server, &format!("/worktrees/{drop_id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["branch_deleted"], true);
    assert!(!branch_exists(repo.path(), "flock/drop"));
}

#[tokio::test]
async fn delete_missing_path_requires_force_then_clears_stale_record() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let created = create_worktree(&server, repo.path(), "missing").await;
    let id = created["record"]["id"].as_str().unwrap().to_string();
    let path = PathBuf::from(created["record"]["path"].as_str().unwrap());
    fs::remove_dir_all(&path).unwrap();

    let (status, missing) = delete(&server, &format!("/worktrees/{id}"), Vec::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("pass force=true to remove the stale record")
    );
    assert!(state.store.get_worktree(&id).unwrap().is_some());

    let (status, removed) = delete(
        &server,
        &format!("/worktrees/{id}"),
        vec![("force", "true".to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["removed"], true);
    assert!(state.store.get_worktree(&id).unwrap().is_none());
}

#[tokio::test]
async fn orphaned_checkout_is_listed_as_missing_and_force_only_forgets_record() {
    let repo_a = repo();
    let repo_b = repo();
    let checkouts = tempfile::tempdir().unwrap();
    let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
    let token = uuid::Uuid::new_v4().to_string();
    Arc::get_mut(&mut state).unwrap().auth_token = Some(token.clone());
    let server = build_router_server(state.clone(), &token).await;
    let create = async |root: &Path, name: &str| {
        let mut request = create_request(root, name, None);
        request["path"] = json!(checkouts.path().join(name));
        let (status, body) = post_json(&server, "/api/v1/worktrees", Vec::new(), request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value::<WorktreeStatusView>(body)
            .unwrap()
            .record
    };
    let a = create(repo_a.path(), "healthy").await;
    let b = create(repo_b.path(), "orphan").await;
    let checkout_b = Path::new(&b.path);
    fs::remove_dir_all(repo_b.path()).unwrap();
    assert!(checkout_b.join(".git").is_file());

    let (status, body) = get(&server, "/api/v1/worktrees", Vec::new()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let views = body["worktrees"].as_array().unwrap();
    assert_eq!(views.len(), 2);
    for (id, exists) in [(a.id.as_str(), true), (b.id.as_str(), false)] {
        let view = views.iter().find(|v| v["record"]["id"] == id).unwrap();
        assert_eq!(view["exists"], exists);
    }

    let route = format!("/api/v1/worktrees/{}", b.id);
    let (status, body) = get(&server, &route, Vec::new()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["record"]["id"], b.id);
    assert_eq!(body["exists"], false);
    assert!(checkout_b.join(".git").is_file());

    let (status, body) = delete(&server, &route, vec![("force", "true".to_string())]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], false);
    assert_eq!(body["record_removed"], true);
    assert!(checkout_b.exists());
    assert!(state.store.get_worktree(&b.id).unwrap().is_none());
    assert!(state.store.get_worktree(&a.id).unwrap().is_some());
}

#[tokio::test]
async fn gc_skips_dirty_and_unmerged_and_respects_merged_only_and_ttl() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;

    let dirty = create_worktree(&server, repo.path(), "gc-dirty").await;
    let dirty_id = dirty["record"]["id"].as_str().unwrap().to_string();
    let dirty_path = PathBuf::from(dirty["record"]["path"].as_str().unwrap());
    fs::write(dirty_path.join("dirty.txt"), "changed\n").unwrap();

    let unmerged = create_worktree(&server, repo.path(), "gc-unmerged").await;
    let unmerged_id = unmerged["record"]["id"].as_str().unwrap().to_string();
    let unmerged_path = PathBuf::from(unmerged["record"]["path"].as_str().unwrap());
    commit_file(
        &unmerged_path,
        "unmerged.txt",
        "unmerged\n",
        "unmerged commit",
    );

    let clean = create_worktree(&server, repo.path(), "gc-clean").await;
    let clean_id = clean["record"]["id"].as_str().unwrap().to_string();

    let (status, result) = post_json(
        &server,
        "/worktrees/gc",
        Vec::new(),
        json!({
            "repo_root": strip_windows_verbatim_prefix(&repo.path().canonicalize().unwrap().to_string_lossy()),
            "merged_only": true,
            "ttl_secs": 3600,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(result["removed"].as_array().unwrap().is_empty());
    let skipped = result["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|entry| entry["id"] == dirty_id && entry["reason"] == "dirty")
    );
    assert!(
        skipped
            .iter()
            .any(|entry| entry["id"] == unmerged_id && entry["reason"] == "unmerged")
    );
    assert!(
        skipped
            .iter()
            .any(|entry| entry["id"] == clean_id && entry["reason"] == "ttl not expired")
    );

    let (status, result) = post_json(
        &server,
        "/worktrees/gc",
        Vec::new(),
        json!({
            "repo_root": strip_windows_verbatim_prefix(&repo.path().canonicalize().unwrap().to_string_lossy()),
            "merged_only": true,
            "ttl_secs": 0,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["removed"], json!([clean_id]));
    assert!(state.store.get_worktree(&clean_id).unwrap().is_none());
    assert!(state.store.get_worktree(&dirty_id).unwrap().is_some());
    assert!(state.store.get_worktree(&unmerged_id).unwrap().is_some());
}

#[path = "support/module_fixture.rs"]
mod module_fixture;

#[tokio::test]
async fn gc_and_forced_delete_refuse_a_replacement_branch() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let created = create_worktree(&server, repo.path(), "switched").await;
    let id = created["record"]["id"].as_str().unwrap();
    let path = Path::new(created["record"]["path"].as_str().unwrap());
    git(path, &["switch", "-c", "replacement"]);
    for dry_run in [true, false] {
        let (status, gc) = post_json(
            &server,
            "/worktrees/gc",
            vec![],
            json!({"dry_run":dry_run, "ttl_secs":0}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{gc}");
        assert_eq!(gc["removed"], json!([]));
        assert_eq!(gc["skipped"][0]["id"], id);
    }
    let (status, body) = delete(
        &server,
        &format!("/worktrees/{id}"),
        vec![("force", "true".into())],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(path.is_dir() && branch_exists(repo.path(), "replacement"));
    assert!(state.store.get_worktree(id).unwrap().is_some());
}

#[tokio::test]
async fn gc_removes_expired_checkout_but_keeps_unmerged_history_and_clears_missing_records() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let created = create_worktree(&server, repo.path(), "expired").await;
    let id = created["record"]["id"].as_str().unwrap();
    let path = Path::new(created["record"]["path"].as_str().unwrap());
    commit_file(path, "unique", "one", "unmerged");
    let missing = create_worktree(&server, repo.path(), "missing").await;
    let gone = missing["record"]["id"].as_str().unwrap();
    fs::remove_dir_all(missing["record"]["path"].as_str().unwrap()).unwrap();
    for dry_run in [true, false] {
        let (status, gc) = post_json(
            &server,
            "/worktrees/gc",
            vec![],
            json!({"dry_run":dry_run, "ttl_secs":0}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{gc}");
        for key in [id, gone] {
            assert!(
                gc["removed"].as_array().unwrap().contains(&json!(key)),
                "{gc}"
            );
            assert_eq!(state.store.get_worktree(key).unwrap().is_some(), dry_run);
        }
        assert_eq!(path.exists(), dry_run);
        assert_eq!(
            git_output(repo.path(), &["show", "refs/heads/flock/expired:unique"]),
            "one"
        );
    }
}

#[tokio::test]
async fn gc_protects_live_rooms_and_branch_drift_in_preview_and_execution() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let active = create_worktree(&server, repo.path(), "room").await;
    let id = active["record"]["id"].as_str().unwrap();
    let path = active["record"]["path"].as_str().unwrap();
    let room = state
        .store
        .create_room(None, &["peer".into()], Some(path), Some(id))
        .unwrap();
    let changed = create_worktree(&server, repo.path(), "switched").await;
    let changed_path = Path::new(changed["record"]["path"].as_str().unwrap());
    git(changed_path, &["switch", "-c", "manual"]);
    for preview in [true, false] {
        let (status, result) = post_json(
            &server,
            "/worktrees/gc",
            vec![],
            json!({"repo_root":repo.path(),"ttl_secs":0,"dry_run":preview}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["removed"], json!([]), "{result}");
        assert_eq!(result["skipped"].as_array().unwrap().len(), 2);
        assert!(Path::new(path).exists() && changed_path.exists());
    }
    state.store.delete_room(&room.id).unwrap();
    let (_, result) = post_json(
        &server,
        "/worktrees/gc",
        vec![],
        json!({"repo_root":repo.path(),"ttl_secs":0}),
    )
    .await;
    assert_eq!(result["removed"], json!([id]));
    assert!(changed_path.exists());
}

#[tokio::test]
async fn gc_preview_and_execution_keep_expired_unmerged_branch() {
    let repo = repo();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let wt = create_worktree(&server, repo.path(), "expiry").await;
    let path = Path::new(wt["record"]["path"].as_str().unwrap());
    commit_file(path, "new", "save", "commit");
    for preview in [true, false] {
        let (_, result) = post_json(
            &server,
            "/worktrees/gc",
            vec![],
            json!({"repo_root":repo.path(),"ttl_secs":0,"dry_run":preview}),
        )
        .await;
        assert_eq!(result["removed"], json!([wt["record"]["id"]]), "{result}");
        assert_eq!(path.exists(), preview);
        assert!(branch_exists(repo.path(), "flock/expiry"));
    }
}

#[tokio::test]
async fn force_forgets_unverifiable_record_but_preserves_local_files() {
    let root = repo();
    let parent = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    let server = server(state.clone()).await;
    let mut req = create_request(root.path(), "preserved", None);
    let checkout = parent.path().join("checkout");
    req["path"] = json!(checkout);
    let (status, created) = post_json(&server, "/worktrees", vec![], req).await;
    assert_eq!(status, StatusCode::OK);
    let id = created["record"]["id"].as_str().unwrap();
    fs::write(checkout.join("local"), "keep").unwrap();
    drop(root);
    let (_, response) = delete(
        &server,
        &format!("/worktrees/{id}"),
        vec![("force", "true".into())],
    )
    .await;
    assert_eq!(response["record_removed"], true);
    assert_eq!(response["removed"], false);
    assert!(state.store.get_worktree(id).unwrap().is_none());
    assert_eq!(fs::read_to_string(checkout.join("local")).unwrap(), "keep");
}
