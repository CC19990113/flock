use flock_core::*;

#[test]
fn room_and_room_requests_keep_legacy_json_compatible() {
    let legacy_room: Room =
        serde_json::from_str(r#"{"id":"room-1","title":"Main","created_at":1,"updated_at":2}"#)
            .unwrap();
    assert!(legacy_room.members.is_empty());
    assert_eq!(legacy_room.default_cwd, None);
    assert_eq!(legacy_room.worktree_id, None);
    assert!(legacy_room.peer_sessions.is_empty());

    let encoded_room = serde_json::to_value(&legacy_room).unwrap();
    assert_eq!(encoded_room["members"], serde_json::json!([]));
    assert!(
        !encoded_room
            .as_object()
            .unwrap()
            .contains_key("default_cwd")
    );

    let legacy_update: UpdateRoomRequest =
        serde_json::from_str(r#"{"title":"Renamed","archived":true}"#).unwrap();
    assert_eq!(legacy_update.members, None);
    assert_eq!(legacy_update.default_cwd, None);
    assert_eq!(legacy_update.worktree_id, None);

    let clear_update: UpdateRoomRequest =
        serde_json::from_str(r#"{"default_cwd":"","worktree_id":"","members":["dsh"]}"#).unwrap();
    assert_eq!(clear_update.default_cwd, Some(String::new()));
    assert_eq!(clear_update.worktree_id, Some(String::new()));
    assert_eq!(clear_update.members, Some(vec!["dsh".into()]));

    let create: CreateRoomRequest = serde_json::from_value(serde_json::json!({
        "members": ["dsh"],
        "default_cwd": "/tmp/repo"
    }))
    .unwrap();
    assert_eq!(create.members, vec!["dsh"]);
    assert_eq!(create.create_worktree, None);
}

#[test]
fn worktree_types_roundtrip_and_use_snake_case_enums() {
    assert_eq!(
        serde_json::to_string(&WorktreeCowBackend::ApfsClonefile).unwrap(),
        "\"apfs_clonefile\""
    );
    assert_eq!(
        serde_json::to_string(&WorktreeArtifactMode::Symlink).unwrap(),
        "\"symlink\""
    );

    let artifact = WorktreeArtifactRecord {
        rel_path: "target/cache".into(),
        mode: WorktreeArtifactMode::Cow,
        logical_bytes: 100,
        physical_bytes: 40,
    };
    let record = WorktreeRecord {
        id: "wt-1".into(),
        repo_root: "/repo".into(),
        name: "feature".into(),
        path: "/repo/.worktrees/feature".into(),
        branch: "feature".into(),
        base_ref: "main".into(),
        cow_backend: WorktreeCowBackend::LinuxReflink,
        sparse_paths: vec!["crates/flock-core".into()],
        artifacts: vec![artifact.clone()],
        room_id: Some("room-1".into()),
        goal_id: Some("goal-1".into()),
        session_id: Some("session-1".into()),
        ttl_secs: Some(3600),
        created_at: 10,
        last_used_at: 20,
    };
    let roundtrip: WorktreeRecord =
        serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
    assert_eq!(roundtrip, record);

    let create = CreateWorktreeRequest {
        repo_root: "/repo".into(),
        name: "feature".into(),
        branch: None,
        base_ref: Some("main".into()),
        path: None,
        sparse_paths: vec![],
        artifact_mode: Some(WorktreeArtifactMode::Shared),
        no_artifacts: false,
        ttl_secs: None,
        room_id: None,
        goal_id: None,
        session_id: None,
    };
    assert_eq!(
        serde_json::from_value::<CreateWorktreeRequest>(serde_json::to_value(&create).unwrap())
            .unwrap(),
        create
    );

    let status = WorktreeStatusView {
        record,
        exists: true,
        dirty: false,
        current_branch: Some("feature".into()),
        head_oid: Some("abc".into()),
        is_merged: false,
        disk: WorktreeDiskUsage {
            logical_bytes: 100,
            physical_bytes: 40,
            estimated_saved_bytes: 60,
        },
    };
    assert_eq!(
        serde_json::from_value::<WorktreeStatusView>(serde_json::to_value(&status).unwrap())
            .unwrap(),
        status
    );

    let merge_request = WorktreeMergeRequest {
        into_branch: Some("main".into()),
        ff_only: true,
    };
    let merge_result = WorktreeMergeResult {
        id: "wt-1".into(),
        merged: true,
        into_branch: "main".into(),
        head_oid: "def".into(),
        message: "merged".into(),
    };
    let gc_request = WorktreeGcRequest {
        repo_root: Some("/repo".into()),
        dry_run: true,
        ttl_secs: Some(60),
        merged_only: true,
    };
    let gc_result = WorktreeGcResult {
        dry_run: true,
        removed: vec!["wt-1".into()],
        skipped: vec![WorktreeGcSkipped {
            id: "wt-2".into(),
            path: "/repo/.worktrees/other".into(),
            reason: "dirty".into(),
        }],
        pruned_git_entries: true,
        freed_estimated_bytes: 42,
    };
    for value in [
        serde_json::to_value(&merge_request).unwrap(),
        serde_json::to_value(&merge_result).unwrap(),
        serde_json::to_value(&gc_request).unwrap(),
        serde_json::to_value(&gc_result).unwrap(),
    ] {
        assert!(value.is_object());
    }
    assert_eq!(artifact.mode, WorktreeArtifactMode::Cow);
}

#[test]
fn worktree_requests_and_records_apply_serde_defaults() {
    let record: WorktreeRecord = serde_json::from_value(serde_json::json!({
        "id": "wt-1",
        "repo_root": "/repo",
        "name": "feature",
        "path": "/repo/.worktrees/feature",
        "branch": "feature",
        "base_ref": "main",
        "cow_backend": "fallback_copy",
        "created_at": 1,
        "last_used_at": 2
    }))
    .unwrap();
    assert!(record.sparse_paths.is_empty());
    assert!(record.artifacts.is_empty());

    let create: CreateWorktreeRequest = serde_json::from_value(serde_json::json!({
        "repo_root": "/repo",
        "name": "feature"
    }))
    .unwrap();
    assert!(create.sparse_paths.is_empty());
    assert!(!create.no_artifacts);

    let merge: WorktreeMergeRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(merge.into_branch, None);
    assert!(!merge.ff_only);

    let gc: WorktreeGcRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(gc.repo_root, None);
    assert!(!gc.dry_run);
    assert_eq!(gc.ttl_secs, None);
    assert!(!gc.merged_only);

    let gc_result: WorktreeGcResult = serde_json::from_value(serde_json::json!({
        "dry_run": false,
        "pruned_git_entries": false,
        "freed_estimated_bytes": 0
    }))
    .unwrap();
    assert!(gc_result.removed.is_empty());
    assert!(gc_result.skipped.is_empty());
}
