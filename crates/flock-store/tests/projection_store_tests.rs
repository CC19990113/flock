use flock_core::{
    now_unix_ms, ManifestEntry, ManifestEntryKind, ProjectionRole, ProjectionStatus,
    WorkspaceManifest, WorkspaceProjectionRecord, WORKSPACE_MANIFEST_SCHEMA_VERSION,
};
use flock_store::FlockStore;

#[test]
fn projection_crud_locks_ttl_and_active_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(&dir.path().join("flock.db")).unwrap();
    let now = now_unix_ms();

    let manifest = WorkspaceManifest {
        schema_version: WORKSPACE_MANIFEST_SCHEMA_VERSION,
        projection_id: "proj-1".into(),
        revision: "rev-1".into(),
        parent_revision: None,
        tree_hash: "0".repeat(64),
        total_files: 1,
        total_bytes: 5,
        entries: vec![ManifestEntry {
            path: "a.txt".into(),
            kind: ManifestEntryKind::Regular,
            blake3: Some("a".repeat(64)),
            size: 5,
            executable: false,
        }],
        created_at: now,
    };

    let rec = WorkspaceProjectionRecord {
        id: "proj-1".into(),
        role: ProjectionRole::Worker,
        peer_hub_id: Some("hub-origin".into()),
        origin_node_id: "node-origin".into(),
        origin_workspace: None,
        sandbox_path: Some("/tmp/sb/node-origin/proj-1".into()),
        status: ProjectionStatus::Ready,
        base_revision: Some("rev-1".into()),
        head_revision: Some("rev-1".into()),
        candidate_revision: None,
        base_manifest_json: Some(serde_json::to_string(&manifest).unwrap()),
        candidate_manifest_json: None,
        file_count: 1,
        size_bytes: 5,
        conflict_summary_json: None,
        last_backup_dir: None,
        last_error: None,
        confirmed: true,
        created_at: now,
        updated_at: now,
        expires_at: Some(now - 1000),
        origin_acked_at: Some(now - 2000),
    };
    store.upsert_workspace_projection(&rec).unwrap();

    let loaded = store.get_workspace_projection("proj-1").unwrap().unwrap();
    assert_eq!(loaded.status, ProjectionStatus::Ready);
    assert_eq!(loaded.file_count, 1);

    // Cross-origin single-writer lock contention.
    let l1 = store
        .try_acquire_projection_lock("proj-1", "task-a", 60_000)
        .unwrap()
        .unwrap();
    assert_eq!(l1.writer_epoch, 1);
    assert!(store
        .try_acquire_projection_lock("proj-1", "task-b", 60_000)
        .unwrap()
        .is_none());
    // While locked, expired projection must NOT be returned for cleanup.
    assert!(store.list_expired_workspace_projections(now).unwrap().is_empty());

    // Same holder renews idempotently.
    let l1_renew = store
        .try_acquire_projection_lock("proj-1", "task-a", 60_000)
        .unwrap()
        .unwrap();
    assert_eq!(l1_renew.writer_epoch, 1);

    store.release_projection_lock("proj-1", Some("task-a")).unwrap();
    assert_eq!(store.list_expired_workspace_projections(now).unwrap().len(), 1);

    let keep = store.list_active_projection_blob_hashes().unwrap();
    assert!(keep.contains(&"a".repeat(64)));

    assert!(store.delete_workspace_projection("proj-1").unwrap().is_some());
    assert!(store.get_workspace_projection("proj-1").unwrap().is_none());
}
