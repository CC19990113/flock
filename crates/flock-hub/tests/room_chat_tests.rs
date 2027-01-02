use axum::{
    Json,
    extract::{Extension, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use flock_core::{
    ChatMessage, CreateRoomRequest, CreateWorktreeRequest, DispatchPreference, FlockError,
    HarnessKind, PeerEndpoint, PeerPermissions, PeerProfile, Room, SendMessageRequest,
    SessionStrategy, TargetRoute, TokenUsage, UpdateRoomRequest, WorktreeArtifactMode, WsUiEvent,
    strip_windows_verbatim_prefix,
};
use flock_hub::{
    HubState,
    auth::AuthRole,
    queue::validate_and_enqueue,
    routes::{
        create_room, get_room_usage, mcp_tools_call, mcp_tools_list, mcp_tools_schema,
        post_message, post_room_message, update_room,
    },
};
use flock_store::FlockStore;
use std::{fs, process::Command, sync::Arc};
use tokio::sync::broadcast::Receiver;

fn hub() -> Arc<HubState> {
    let state = HubState::new(FlockStore::open_in_memory().unwrap());
    for id in ["alpha", "beta"] {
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

fn room_request(members: &[&str]) -> CreateRoomRequest {
    CreateRoomRequest {
        title: Some("Planning".into()),
        members: members.iter().map(|s| s.to_string()).collect(),
        default_cwd: None,
        worktree_id: None,
        create_worktree: None,
        peer_models: std::collections::HashMap::new(),
    }
}

fn message(room_id: &str) -> SendMessageRequest {
    SendMessageRequest {
        room_id: Some(room_id.into()),
        room_title: None,
        from_peer: None,
        from_session: None,
        content: "Planning update".into(),
        targets: vec![],
        attachments: None,
        reply_to: None,
    }
}

fn existing(peer: &str, session: &str) -> TargetRoute {
    TargetRoute {
        peer_id: peer.into(),
        session_strategy: SessionStrategy::Existing {
            session_id: session.into(),
            fallback_to_new: false,
        },
        model: None,
    }
}

fn assert_room_update(events: &mut Receiver<WsUiEvent>, expected: &Room) {
    let rooms: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            WsUiEvent::RoomUpdated(room) => Some(room),
            _ => None,
        })
        .collect();
    assert_eq!(rooms, std::slice::from_ref(expected));
}

#[tokio::test]
async fn autonomous_room_call_cannot_add_an_outside_peer_or_publish_partial_state() {
    let state = hub();
    let room = state
        .store
        .create_room(Some("Planning"), &["alpha".into()], None, None)
        .unwrap();
    let mut events = state.ui_tx.subscribe();
    let mut req = message(&room.id);
    req.from_peer = Some("alpha-alias".into());
    req.room_title = Some("must not change".into());
    req.targets = vec![
        existing("human", "ignored"),
        existing("@beta-alias", "review"),
    ];
    let error = validate_and_enqueue(&state, req).await.unwrap_err();
    assert!(
        matches!(error, FlockError::PermissionDenied(ref msg) if msg.contains("not a member")),
        "{error}"
    );
    assert!(
        state
            .store
            .list_room_messages(&room.id, 10)
            .unwrap()
            .is_empty()
    );
    assert!(state.store.list_deliveries(None, 10).unwrap().is_empty());
    assert_eq!(state.store.get_room(&room.id).unwrap().unwrap(), room);
    assert!(events.try_recv().is_err());

    state
        .store
        .set_room_members(&room.id, &["alpha".into(), "beta".into()])
        .unwrap();
    let mut allowed = message(&room.id);
    allowed.from_peer = Some("alpha-alias".into());
    allowed.targets = vec![existing("@beta-alias", "review")];
    let sent = validate_and_enqueue(&state, allowed).await.unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    assert_eq!(sent.deliveries[0].target_peer, "beta");
}

#[tokio::test]
async fn autonomous_nonmember_cannot_invoke_a_room_member() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["beta".into()], None, None)
        .unwrap();
    let mut req = message(&room.id);
    req.from_peer = Some("alpha".into());
    req.targets = vec![existing("beta", "review")];
    assert!(matches!(
        validate_and_enqueue(&state, req).await,
        Err(FlockError::PermissionDenied(_))
    ));
    assert!(state.store.list_deliveries(None, 10).unwrap().is_empty());
}

#[tokio::test]
async fn autonomous_new_room_bootstraps_both_participants_and_preserves_its_result() {
    let state = hub();
    let mut req = message("");
    req.room_id = None;
    req.from_peer = Some("alpha".into());
    req.targets = vec![existing("beta", "review")];
    let sent = validate_and_enqueue(&state, req).await.unwrap();
    let room = state.store.get_room(&sent.room_id).unwrap().unwrap();
    assert_eq!(room.members, ["alpha", "beta"]);
    let (published, _) = state
        .store
        .write_room_summary(
            &room.id,
            "alpha",
            Some(flock_store::RoomSummaryDraft {
                content: "Current result".into(),
                source_message_id: Some(sent.message_id),
                completed: vec![],
                open_issues: vec![],
                next_steps: vec![],
                conclusion: None,
            }),
            Some(0),
            None,
        )
        .unwrap();
    let mut reply = message(&room.id);
    reply.from_peer = Some("beta".into());
    reply.content = "Reviewed the evidence".into();
    reply.targets = vec![existing("human", "ignored")];
    validate_and_enqueue(&state, reply).await.unwrap();
    assert_eq!(
        state.store.get_room(&room.id).unwrap().unwrap().summary,
        published.summary
    );
}

#[tokio::test]
async fn room_summary_http_rejects_missing_peer_and_scopes_source_reads() {
    let state = HubState::with_tokens(
        FlockStore::open_in_memory().unwrap(),
        Some("test-peer".into()),
        Some("test-admin".into()),
    );
    let room = state
        .store
        .create_room(None, &["chatgpt".into()], None, None)
        .unwrap();
    let other = state
        .store
        .create_room(None, &["claude".into()], None, None)
        .unwrap();
    state
        .store
        .insert_message(&ChatMessage {
            id: "summary-source".into(),
            room_id: room.id.clone(),
            from_peer: "human".into(),
            from_session: None,
            content: "Evidence".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 1,
            token_usage: None,
        })
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = flock_hub::build_router(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/api/v1/rooms/{}", room.id);
    let denied = client
        .patch(&url)
        .bearer_auth("test-peer")
        .json(&serde_json::json!({"members":["chatgpt","claude"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let denied = client
        .put(format!("{url}/summary"))
        .bearer_auth("test-peer")
        .json(&serde_json::json!({"content":"forged"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(
        state
            .store
            .get_room(&room.id)
            .unwrap()
            .unwrap()
            .summary
            .is_none()
    );
    let published = client
        .put(format!("{url}/summary"))
        .bearer_auth("test-admin")
        .json(&serde_json::json!({"content":"Conclusion","source_message_id":"summary-source"}))
        .send()
        .await
        .unwrap();
    assert_eq!(published.status(), StatusCode::OK);
    let published: Room = published.json().await.unwrap();
    assert_eq!(published.summary.unwrap().updated_by, "human");
    let read = client
        .get(format!("{url}/messages/summary-source"))
        .bearer_auth("test-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let foreign = client
        .get(format!(
            "http://{address}/api/v1/rooms/{}/messages/summary-source",
            other.id
        ))
        .bearer_auth("test-admin")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    task.abort();
}

#[tokio::test]
async fn create_rejects_invalid_members_before_creating_a_room() {
    let state = hub();
    for members in [
        &[][..],
        &["human"],
        &["alpha", "@Human"],
        &["alpha", " @human "],
        &["alpha", "  "],
    ] {
        let err = create_room(State(state.clone()), Json(room_request(members)))
            .await
            .unwrap_err()
            .0;
        assert!(
            matches!(err, FlockError::InvalidRequest(_)),
            "{members:?}: {err}"
        );
    }
    let err = create_room(
        State(state.clone()),
        Json(room_request(&["alpha", "missing"])),
    )
    .await
    .unwrap_err()
    .0;
    assert!(matches!(err, FlockError::NotFound(_)));
    assert!(state.store.list_rooms().unwrap().is_empty());
}

#[tokio::test]
async fn create_persists_canonical_members_and_broadcasts_the_room() {
    let state = hub();
    let mut events = state.ui_tx.subscribe();
    let mut req = room_request(&[" @BETA-alias ", "alpha", "beta", "ALPHA"]);
    req.default_cwd = Some(" /project ".into());
    let Json(room) = create_room(State(state.clone()), Json(req))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(room.members, ["beta", "alpha"]);
    assert_eq!(room.default_cwd.as_deref(), Some("/project"));
    assert_eq!(state.store.get_room(&room.id).unwrap().unwrap(), room);
    assert_room_update(&mut events, &room);
}

#[path = "support/module_fixture.rs"]
mod module_fixture;

#[tokio::test]
async fn create_validates_first_then_links_a_real_worktree_and_defaults_the_cwd() {
    let state = hub();
    module_fixture::enable(&state, flock_core::ModuleId::Worktree).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let path = dir.path().join("checkout");
    fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.name=Room Tests",
                "-c",
                "user.email=rooms@localhost",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    fs::write(root.join("plan"), "one").unwrap();
    git(&["add", "plan"]);
    git(&["commit", "--no-gpg-sign", "-qm", "Seed test repository"]);
    fs::create_dir(root.join("target")).unwrap();
    fs::write(root.join("target/output"), "built").unwrap();

    let mut req = room_request(&["alpha", "missing"]);
    req.create_worktree = Some(CreateWorktreeRequest {
        repo_root: root.display().to_string(),
        name: "planning".into(),
        path: Some(path.display().to_string()),
        branch: None,
        base_ref: None,
        sparse_paths: vec![],
        artifact_mode: Some(WorktreeArtifactMode::Cow),
        no_artifacts: false,
        ttl_secs: Some(3600),
        room_id: None,
        goal_id: None,
        session_id: None,
    });
    let err = create_room(State(state.clone()), Json(req.clone()))
        .await
        .unwrap_err()
        .0;
    assert!(matches!(err, FlockError::NotFound(_)));
    assert!(!path.exists());
    assert!(
        state
            .store
            .list_worktrees(None, None, None)
            .unwrap()
            .is_empty()
    );

    req.members.pop();
    // Older desktop clients also send the source as the default directory.
    req.default_cwd = Some(root.display().to_string());
    let mut invalid = req.clone();
    invalid.create_worktree.as_mut().unwrap().name = "bad/name".into();
    let err = create_room(State(state.clone()), Json(invalid))
        .await
        .unwrap_err()
        .0;
    assert!(matches!(err, FlockError::InvalidRequest(_)));
    assert!(!path.exists());
    assert!(state.store.list_rooms().unwrap().is_empty());

    let Json(room) = create_room(State(state.clone()), Json(req))
        .await
        .map_err(|e| e.0)
        .unwrap();
    let id = room.worktree_id.as_deref().unwrap();
    assert!(id.starts_with("wt-"));
    let record = state.store.get_worktree(id).unwrap().unwrap();
    assert_eq!(record.room_id.as_deref(), Some(room.id.as_str()));
    assert_eq!(
        record.path,
        strip_windows_verbatim_prefix(&path.canonicalize().unwrap().to_string_lossy())
    );
    assert_eq!(room.default_cwd.as_deref(), Some(record.path.as_str()));
    assert_eq!(record.ttl_secs, Some(3600));
    assert_eq!(record.artifacts.len(), 1);
    assert_eq!(record.artifacts[0].rel_path, "target");
    assert_eq!(record.artifacts[0].mode, WorktreeArtifactMode::Cow);
    let output = path.join("target/output");
    assert_eq!(fs::read_to_string(&output).unwrap(), "built");
    fs::write(output, "rebuilt").unwrap();
    assert_eq!(
        fs::read_to_string(root.join("target/output")).unwrap(),
        "built"
    );
    assert!(path.join(".git").is_file());
    assert_eq!(fs::read_to_string(path.join("plan")).unwrap(), "one");
    assert_eq!(state.store.get_room(&room.id).unwrap().unwrap(), room);

    // Bind a second room to the same checkout. Only alpha gets an override.
    let mut shared = room_request(&["alpha", "beta"]);
    shared.worktree_id = Some(id.to_string());
    let Json(other) = create_room(State(state.clone()), Json(shared))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(other.default_cwd, room.default_cwd);
    let mut seed = message(&other.id);
    seed.targets.push(existing("alpha", "old"));
    validate_and_enqueue(&state, seed).await.unwrap();
    let peer_path = root.parent().unwrap().join("peer-checkout");
    let member = serde_json::from_value(serde_json::json!({
        "repo_root": root, "path":peer_path, "room_id":other.id, "peer_id":"alpha",
        "name":"independent", "no_artifacts":true
    }))
    .unwrap();
    let Json(view) = flock_hub::worktrees::create_worktree_route(
        State(state.clone()),
        Extension(AuthRole::Admin),
        Json(member),
    )
    .await
    .map_err(|e| e.0)
    .unwrap();
    let sent = validate_and_enqueue(&state, message(&other.id))
        .await
        .unwrap();
    assert_eq!(
        sent.deliveries[0].session_strategy,
        SessionStrategy::New {
            title: None,
            cwd: Some(view.record.path.clone())
        }
    );
    assert_eq!(
        sent.deliveries[1].session_strategy,
        SessionStrategy::New {
            title: None,
            cwd: room.default_cwd.clone()
        }
    );
    assert_eq!(
        state.store.get_room(&room.id).unwrap().unwrap().default_cwd,
        room.default_cwd
    );

    let explicit = TargetRoute {
        peer_id: "alpha".into(),
        session_strategy: SessionStrategy::New {
            title: Some("explicit".into()),
            cwd: other.default_cwd.clone(),
        },
        model: None,
    };
    let mut req = message(&other.id);
    req.targets = vec![explicit.clone()];
    let sent = validate_and_enqueue(&state, req).await.unwrap();
    let draft = serde_json::from_value(serde_json::json!({
        "op_id":"explicit-checkout", "content":"inspect", "targets":["alpha"], "routes":[explicit]
    }))
    .unwrap();
    let preview = flock_hub::room_policy::resolve_human_channel(&state, &other.id, &draft)
        .await
        .unwrap();
    assert_eq!(
        (
            &preview.plan.targets[0].session_strategy,
            &sent.deliveries[0].session_strategy
        ),
        (&explicit.session_strategy, &explicit.session_strategy)
    );
}

#[tokio::test]
async fn update_room_updates_members_clears_cwd_preserves_worktree_and_hydrates() {
    let state = hub();
    let room = state
        .store
        .create_room(
            None,
            &["alpha".into()],
            Some("/project"),
            Some("wt-planning"),
        )
        .unwrap();
    let mut seed = message(&room.id);
    seed.targets.push(existing("alpha", "planning"));
    validate_and_enqueue(&state, seed).await.unwrap();

    let mut events = state.ui_tx.subscribe();
    let req = UpdateRoomRequest {
        members: Some(vec!["@BETA-alias".into(), "alpha".into(), "beta".into()]),
        default_cwd: Some("".into()),
        worktree_id: None,
        ..Default::default()
    };
    let Json(updated) = update_room(Path(room.id.clone()), State(state.clone()), Json(req))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(updated.members, ["beta", "alpha"]);
    assert_eq!(updated.default_cwd, None);
    assert_eq!(updated.worktree_id.as_deref(), Some("wt-planning"));
    assert_eq!(updated.peer_sessions["alpha"], "planning");

    let invalid = UpdateRoomRequest {
        members: Some(vec![]),
        ..Default::default()
    };
    let err = update_room(Path(room.id.clone()), State(state.clone()), Json(invalid))
        .await
        .unwrap_err()
        .0;
    assert!(matches!(err, FlockError::InvalidRequest(_)));
    assert_eq!(state.store.get_room(&room.id).unwrap().unwrap(), updated);
    assert_room_update(&mut events, &updated);
}

#[tokio::test]
async fn broadcast_reuses_room_sessions_before_starting_sessions_in_the_room_workspace() {
    let state = hub();
    state
        .store
        .upsert_session(
            &serde_json::from_value(serde_json::json!({
                "peer_id": "alpha", "session_id": "planning", "workspace_path": "/project",
                "updated_at": 10,
            }))
            .unwrap(),
        )
        .unwrap();
    let room = state
        .store
        .create_room(
            None,
            &["alpha".into(), "beta".into()],
            Some("/project"),
            None,
        )
        .unwrap();
    let mut seed = message(&room.id);
    seed.targets.push(existing("alpha", "planning"));
    validate_and_enqueue(&state, seed).await.unwrap();

    let sent = validate_and_enqueue(&state, message(&room.id))
        .await
        .unwrap();
    assert_eq!(sent.deliveries.len(), 2);
    let alpha = &sent.deliveries[0];
    assert_eq!(alpha.target_peer, "alpha");
    assert_eq!(alpha.target_session.as_deref(), Some("planning"));
    assert_eq!(
        alpha.session_strategy,
        SessionStrategy::Existing {
            session_id: "planning".into(),
            fallback_to_new: true,
        }
    );
    let beta = &sent.deliveries[1];
    assert_eq!(beta.target_peer, "beta");
    assert_eq!(
        beta.session_strategy,
        SessionStrategy::New {
            title: None,
            cwd: Some("/project".into()),
        }
    );
}

#[tokio::test]
async fn broadcast_uses_auto_without_session_or_cwd_and_rejects_empty_room_targets() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["alpha".into()], None, None)
        .unwrap();
    let sent = validate_and_enqueue(&state, message(&room.id))
        .await
        .unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    assert_eq!(sent.deliveries[0].target_peer, "alpha");
    assert_eq!(sent.deliveries[0].session_strategy, SessionStrategy::Auto);

    let empty = state.store.ensure_room(None, None).unwrap();
    for room_id in [None, Some("missing"), Some(empty.id.as_str())] {
        let mut req = message(&room.id);
        req.room_id = room_id.map(str::to_owned);
        let err = validate_and_enqueue(&state, req).await.unwrap_err();
        assert!(
            matches!(err, FlockError::InvalidRequest(_)),
            "{room_id:?}: {err}"
        );
    }
    assert_eq!(state.store.list_rooms().unwrap().len(), 2);
    assert!(
        state
            .store
            .list_room_messages(&empty.id, 1)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn broadcast_from_non_human_member_skips_sender() {
    let state = hub();
    let room = state
        .store
        .create_room(
            None,
            &["alpha".into(), "beta".into()],
            Some("/project"),
            None,
        )
        .unwrap();
    let mut req = message(&room.id);
    req.from_peer = Some("alpha".into());
    let sent = validate_and_enqueue(&state, req).await.unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    assert_eq!(sent.deliveries[0].from_peer, "alpha");
    assert_eq!(sent.deliveries[0].target_peer, "beta");

    let solo = state
        .store
        .create_room(None, &["alpha-alias".into()], None, None)
        .unwrap();
    let mut req = message(&solo.id);
    req.from_peer = Some("alpha".into());
    let err = validate_and_enqueue(&state, req).await.unwrap_err();
    assert!(matches!(err, FlockError::InvalidRequest(_)));
}

#[tokio::test]
async fn explicit_new_target_auto_joins_room_and_broadcasts_update() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["alpha".into()], None, None)
        .unwrap();
    let mut events = state.ui_tx.subscribe();
    let mut req = message(&room.id);
    req.targets.push(existing("@beta-alias", "review"));
    validate_and_enqueue(&state, req.clone()).await.unwrap();

    let updated = state.store.get_room(&room.id).unwrap().unwrap();
    assert_eq!(updated.members, ["alpha", "beta"]);
    assert_eq!(updated.peer_sessions["beta"], "review");

    // Sending again to an existing member must not emit a second membership update.
    validate_and_enqueue(&state, req).await.unwrap();
    assert_room_update(&mut events, &updated);
}

fn peer_headers(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-flock-peer", value.parse().unwrap());
    headers
}

fn invalid_peer_headers() -> [HeaderMap; 7] {
    let mut malformed = HeaderMap::new();
    malformed.insert("x-flock-peer", HeaderValue::from_bytes(b"\xff").unwrap());
    let mut duplicate = peer_headers("alpha");
    duplicate.append("x-flock-peer", HeaderValue::from_static("beta"));
    [
        HeaderMap::new(),
        peer_headers("  "),
        malformed,
        duplicate,
        peer_headers("alpha,beta"),
        peer_headers("@"),
        peer_headers("@ alpha"),
    ]
}

#[tokio::test]
async fn peer_message_rejects_invalid_or_conflicting_senders_before_enqueue() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["beta".into()], None, None)
        .unwrap();
    let cases = invalid_peer_headers().map(|h| (h, Some("alpha")));
    for (headers, sender) in cases.into_iter().chain([
        (HeaderMap::new(), None),
        (peer_headers("Human"), None),
        (peer_headers("unregistered"), None),
        (peer_headers("alpha"), Some("human")),
        (peer_headers("alpha"), Some(" HuMaN ")),
        (peer_headers("alpha"), Some("beta")),
        (peer_headers("alpha"), Some("unknown")),
        (peer_headers("alpha"), Some(" ")),
    ]) {
        let mut req = message(&room.id);
        req.from_peer = sender.map(str::to_owned);
        let role = Extension(AuthRole::Peer);
        let global = post_message(
            State(state.clone()),
            role,
            headers.clone(),
            Json(req.clone()),
        )
        .await;
        let scoped = post_room_message(
            Path(room.id.clone()),
            State(state.clone()),
            role,
            headers,
            Json(req),
        )
        .await;
        for result in [global, scoped] {
            let err = result.unwrap_err();
            assert!(
                matches!(err.0, FlockError::PermissionDenied(_)),
                "{sender:?}: {}",
                err.0
            );
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }
    }
    assert!(
        state
            .store
            .list_room_messages(&room.id, 1)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn peer_message_uses_registered_sender_for_omissions_and_matching_aliases() {
    let state = hub();
    for (scoped, caller, sender) in [
        (false, " @ALPHA-alias ", None),
        (true, "alpha", None),
        (false, "alpha", Some("@alpha-alias")),
        (true, " @ALPHA-alias ", Some("alpha")),
    ] {
        let room = state
            .store
            .create_room(None, &["alpha".into(), "beta".into()], None, None)
            .unwrap();
        let mut req = message(&room.id);
        req.from_peer = sender.map(str::to_owned);
        let role = Extension(AuthRole::Peer);
        let headers = peer_headers(caller);
        let Json(sent) = if scoped {
            post_room_message(
                Path(room.id),
                State(state.clone()),
                role,
                headers,
                Json(req),
            )
            .await
        } else {
            post_message(State(state.clone()), role, headers, Json(req)).await
        }
        .map_err(|e| e.0)
        .unwrap();
        let stored = state.store.get_message(&sent.message_id).unwrap().unwrap();
        assert_eq!(stored.from_peer, "alpha");
        assert_eq!(sent.deliveries.len(), 1);
        assert_eq!(sent.deliveries[0].target_peer, "beta");
    }
}

#[tokio::test]
async fn mcp_tool_routes_require_a_peer_header_except_for_admin() {
    use axum::{body::Body, handler::Handler, http::Request};

    let state = hub();
    let invalid = invalid_peer_headers().map(|headers| (AuthRole::Peer, headers, true));
    for (role, headers, denied) in invalid.into_iter().chain([
        (AuthRole::Federation, HeaderMap::new(), true),
        (AuthRole::Admin, HeaderMap::new(), false),
        (AuthRole::Peer, peer_headers("alpha"), false),
    ]) {
        let request = || {
            let mut req = Request::post("/")
                .extension(role)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"server":"missing","tool":"missing"}"#))
                .unwrap();
            req.headers_mut().extend(headers.clone());
            req
        };
        let list = Handler::call(mcp_tools_list, request(), state.clone()).await;
        let schema = Handler::call(mcp_tools_schema, request(), state.clone()).await;
        let call = Handler::call(mcp_tools_call, request(), state.clone()).await;
        let expected = if denied {
            [StatusCode::FORBIDDEN; 3]
        } else {
            [StatusCode::OK, StatusCode::NOT_FOUND, StatusCode::NOT_FOUND]
        };
        assert_eq!(
            [list.status(), schema.status(), call.status()],
            expected,
            "{role:?} {headers:?}"
        );
    }
}

#[tokio::test]
async fn post_room_message_routes_into_path_room_id() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["alpha".into()], None, None)
        .unwrap();
    let mut req = message("ignored-body-room");
    req.from_peer = Some("human".into());

    let Json(sent) = post_room_message(
        Path(room.id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        HeaderMap::new(),
        Json(req),
    )
    .await
    .map_err(|e| e.0)
    .unwrap();
    assert_eq!(sent.room_id, room.id);
    let stored = state.store.get_message(&sent.message_id).unwrap().unwrap();
    assert_eq!(stored.room_id, room.id);
    assert_eq!(stored.from_peer, "human");
    assert_eq!(sent.deliveries.len(), 1);
    let delivery = state
        .store
        .get_delivery(&sent.deliveries[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(delivery.room_id, room.id);
    assert_eq!(delivery.message_id, sent.message_id);
    assert_eq!(delivery.target_peer, "alpha");
}

#[tokio::test]
async fn first_send_announces_the_new_room_with_members_and_sessions() {
    let state = hub();
    let mut events = state.ui_tx.subscribe();
    let mut req = message("");
    req.room_id = None;
    req.targets.push(existing("@beta-alias", "review"));
    let sent = validate_and_enqueue(&state, req).await.unwrap();
    let room = state.store.get_room(&sent.room_id).unwrap().unwrap();
    assert_eq!(room.members, ["beta"]);
    assert_eq!(room.peer_sessions["beta"], "review");
    assert_room_update(&mut events, &room);
}

#[tokio::test]
async fn broadcast_checks_every_member_before_enqueue_and_honors_cloud_opt_in() {
    let state = hub();
    let room = state
        .store
        .create_room(
            None,
            &["alpha".into(), "beta".into()],
            Some("/project"),
            None,
        )
        .unwrap();
    let mut seed = message(&room.id);
    seed.targets.push(existing("alpha", "planning"));
    validate_and_enqueue(&state, seed).await.unwrap();

    let mut beta = state.store.get_peer("beta").unwrap().unwrap();
    beta.harness_kind = HarnessKind::Cloud;
    beta.endpoint = PeerEndpoint::CloudPull {
        node_id: None,
        token_id: None,
    };
    let mut events = state.ui_tx.subscribe();
    for (callable, reason) in [(false, "can_be_called"), (true, "not opted in")] {
        beta.permissions.can_be_called = callable;
        state.store.upsert_peer(&beta).unwrap();
        let error = validate_and_enqueue(&state, message(&room.id))
            .await
            .unwrap_err();
        assert!(
            matches!(error, FlockError::PermissionDenied(ref msg) if msg.contains(reason)),
            "{error}"
        );
        assert_eq!(
            state.store.list_room_messages(&room.id, 10).unwrap().len(),
            1
        );
        assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 1);
    }

    let req = UpdateRoomRequest {
        cloud_opt_in_peers: Some(vec!["@beta-alias".into()]),
        ..Default::default()
    };
    let Json(updated) = update_room(Path(room.id.clone()), State(state.clone()), Json(req))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(updated.cloud_opt_in_peers, ["beta"]);
    assert_eq!(updated.members, room.members);
    assert_eq!(updated.peer_sessions["alpha"], "planning");
    assert_eq!(updated.default_cwd, room.default_cwd);
    assert_room_update(&mut events, &updated);
    let sent = validate_and_enqueue(&state, message(&room.id))
        .await
        .unwrap();
    assert_eq!(sent.deliveries.len(), 2);
}

#[tokio::test]
async fn admin_post_message_honors_x_flock_peer_and_rejects_federation_role() {
    let state = hub();
    let room = state
        .store
        .create_room(None, &["alpha".into(), "beta".into()], None, None)
        .unwrap();

    // Admin with x-flock-peer header and omitted from_peer must NOT default to human.
    let mut req = message(&room.id);
    req.from_peer = None;
    let Json(sent) = post_message(
        State(state.clone()),
        Extension(AuthRole::Admin),
        peer_headers(" @ALPHA-alias "),
        Json(req.clone()),
    )
    .await
    .map_err(|e| e.0)
    .unwrap();
    let stored = state.store.get_message(&sent.message_id).unwrap().unwrap();
    assert_eq!(stored.from_peer, "alpha");

    // Admin with explicit scoped room endpoint and x-flock-peer header also resolves sender.
    let mut scoped_req = req.clone();
    scoped_req.content = "Scoped planning update".into();
    let Json(scoped) = post_room_message(
        Path(room.id.clone()),
        State(state.clone()),
        Extension(AuthRole::Admin),
        peer_headers("beta"),
        Json(scoped_req),
    )
    .await
    .map_err(|e| e.0)
    .unwrap();
    let stored_scoped = state.store.get_message(&scoped.message_id).unwrap().unwrap();
    assert_eq!(stored_scoped.from_peer, "beta");

    // Federation role is rejected outright.
    let err = post_message(
        State(state),
        Extension(AuthRole::Federation),
        HeaderMap::new(),
        Json(req),
    )
    .await
    .unwrap_err();
    assert!(matches!(err.0, FlockError::PermissionDenied(_)));
    assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn room_peer_models_validate_normalize_and_persist_across_create_and_update() {
    let state = hub();
    state
        .store
        .upsert_peer(&PeerProfile {
            id: "pi".into(),
            display_name: "Pi".into(),
            aliases: vec!["pi-alias".into()],
            harness_kind: HarnessKind::Pi,
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        })
        .unwrap();
    state
        .store
        .upsert_peer(&PeerProfile {
            id: "zcode".into(),
            display_name: "ZCode".into(),
            aliases: vec![],
            harness_kind: HarnessKind::ZCode,
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            permissions: PeerPermissions::default(),
        })
        .unwrap();

    // Unsupported harness (DshDesktop = alpha) rejected with 400.
    let mut dsh_req = room_request(&["alpha", "pi"]);
    dsh_req
        .peer_models
        .insert("alpha".into(), "some-model".into());
    let err = create_room(State(state.clone()), Json(dsh_req))
        .await
        .unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);

    // Unsupported harness (ZCode) rejected with 400.
    let mut zcode_req = room_request(&["zcode", "pi"]);
    zcode_req
        .peer_models
        .insert("zcode".into(), "some-model".into());
    let err = create_room(State(state.clone()), Json(zcode_req))
        .await
        .unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);

    // Flag-like model rejected with 400.
    let mut bad_flag_req = room_request(&["pi"]);
    bad_flag_req.peer_models.insert("pi".into(), "--bad".into());
    let err = create_room(State(state.clone()), Json(bad_flag_req))
        .await
        .unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);

    // Valid model normalized via alias and trimmed; whitespace entries dropped (even for alpha).
    let mut ok_req = room_request(&["pi", "alpha"]);
    ok_req
        .peer_models
        .insert("@pi-alias".into(), "  openai/gpt-5  ".into());
    ok_req.peer_models.insert("alpha".into(), "   ".into());
    let Json(created) = create_room(State(state.clone()), Json(ok_req))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(
        created.peer_models.get("pi").map(String::as_str),
        Some("openai/gpt-5")
    );
    assert!(!created.peer_models.contains_key("alpha"));

    // Update room rejects unsupported harness without mutating stored models.
    let mut bad_update = UpdateRoomRequest::default();
    bad_update.peer_models = Some(
        [("zcode".to_string(), "model-x".to_string())]
            .into_iter()
            .collect(),
    );
    let err = update_room(Path(created.id.clone()), State(state.clone()), Json(bad_update))
        .await
        .unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        state
            .store
            .get_room(&created.id)
            .unwrap()
            .unwrap()
            .peer_models
            .get("pi")
            .map(String::as_str),
        Some("openai/gpt-5")
    );

    // Update room can clear peer_models with empty map.
    let mut clear_update = UpdateRoomRequest::default();
    clear_update.peer_models = Some(std::collections::HashMap::new());
    let Json(cleared) =
        update_room(Path(created.id.clone()), State(state.clone()), Json(clear_update))
            .await
            .map_err(|e| e.0)
            .unwrap();
    assert!(cleared.peer_models.is_empty());
}

#[tokio::test]
async fn room_usage_endpoint_aggregates_and_checks_existence() {
    let state = hub();
    let room = state
        .store
        .create_room(Some("Usage"), &["alpha".into(), "beta".into()], None, None)
        .unwrap();
    let exact = TokenUsage {
        input_tokens: 40,
        output_tokens: 10,
        cache_read_tokens: 5,
        cache_write_tokens: 2,
        total_tokens: 57,
        estimated: false,
    };
    let estimated = TokenUsage::estimate_from_text("hello!", "world!!");
    state
        .store
        .insert_message(&ChatMessage {
            id: "u-1".into(),
            room_id: room.id.clone(),
            from_peer: "alpha".into(),
            from_session: None,
            content: "exact".into(),
            reply_to: None,
            hop_count: 1,
            attachments: vec![],
            created_at: 10,
            token_usage: Some(exact),
        })
        .unwrap();
    state
        .store
        .insert_message(&ChatMessage {
            id: "u-2".into(),
            room_id: room.id.clone(),
            from_peer: "beta".into(),
            from_session: None,
            content: "estimated".into(),
            reply_to: None,
            hop_count: 1,
            attachments: vec![],
            created_at: 20,
            token_usage: Some(estimated.clone()),
        })
        .unwrap();

    let Json(summary) = get_room_usage(Path(room.id.clone()), State(state.clone()))
        .await
        .map_err(|e| e.0)
        .unwrap();
    assert_eq!(summary.room_id, room.id);
    assert_eq!(summary.message_count, 2);
    assert_eq!(summary.estimated_count, 1);
    assert_eq!(summary.total_tokens, 57 + estimated.total_tokens);
    assert_eq!(summary.by_peer["alpha"].total_tokens, 57);
    assert_eq!(summary.by_peer["beta"].total_tokens, estimated.total_tokens);

    let err = get_room_usage(Path("room-missing".into()), State(state))
        .await
        .unwrap_err();
    assert_eq!(err.into_response().status(), StatusCode::NOT_FOUND);
}
