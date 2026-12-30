use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FlockError, SessionStrategy, WorktreeArtifactMode,
    WorktreeArtifactRecord, WorktreeCowBackend, WorktreeRecord,
};
use flock_store::FlockStore;
use rusqlite::Connection;

fn sample_worktree(
    id: &str,
    repo_root: &str,
    path: &str,
    room_id: Option<&str>,
    goal_id: Option<&str>,
    last_used_at: i64,
) -> WorktreeRecord {
    WorktreeRecord {
        id: id.into(),
        repo_root: repo_root.into(),
        name: id.into(),
        path: path.into(),
        branch: format!("branch-{id}"),
        base_ref: "main".into(),
        cow_backend: WorktreeCowBackend::FallbackCopy,
        sparse_paths: vec!["src".into()],
        artifacts: vec![WorktreeArtifactRecord {
            rel_path: "target".into(),
            mode: WorktreeArtifactMode::Skip,
            logical_bytes: 10,
            physical_bytes: 0,
        }],
        room_id: room_id.map(str::to_string),
        goal_id: goal_id.map(str::to_string),
        session_id: Some(format!("session-{id}")),
        ttl_secs: Some(300),
        created_at: 1,
        last_used_at,
    }
}

fn insert_message(
    store: &FlockStore,
    id: &str,
    room_id: &str,
    from_peer: &str,
    from_session: Option<&str>,
    created_at: i64,
) {
    store
        .insert_message(&ChatMessage {
            id: id.into(),
            room_id: room_id.into(),
            from_peer: from_peer.into(),
            from_session: from_session.map(str::to_string),
            content: id.into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at,
            token_usage: None,
        })
        .unwrap();
}

fn insert_delivery(
    store: &FlockStore,
    id: &str,
    message_id: &str,
    room_id: &str,
    target_peer: &str,
    target_session: Option<&str>,
    updated_at: i64,
) {
    store
        .insert_delivery(&DeliveryRecord {
            id: id.into(),
            message_id: message_id.into(),
            room_id: room_id.into(),
            from_peer: "sender".into(),
            target_peer: target_peer.into(),
            target_session: target_session.map(str::to_string),
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: updated_at,
            updated_at,
            delivered_at: Some(updated_at),
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();
}

#[test]
fn room_methods_normalize_members_and_workspace_values() {
    let store = FlockStore::open_in_memory().unwrap();
    let created = store
        .create_room(
            Some("  "),
            &[
                " @PeerA ".into(),
                "human".into(),
                "peera".into(),
                "PeerB".into(),
                "".into(),
            ],
            Some(" /tmp/repo "),
            Some(" wt-1 "),
        )
        .unwrap();
    assert_eq!(created.members, vec!["peera", "peerb"]);
    assert!(created.title.starts_with("Room room-"));
    assert_eq!(created.default_cwd.as_deref(), Some("/tmp/repo"));
    assert_eq!(created.worktree_id.as_deref(), Some("wt-1"));

    let stored = store.get_room(&created.id).unwrap().unwrap();
    assert_eq!(stored.members, vec!["peera", "peerb"]);
    assert!(
        store
            .create_room(Some("invalid"), &[" human ".into()], None, None)
            .is_err()
    );

    let set = store
        .set_room_members(
            &created.id,
            &["PeerC".into(), "human".into(), "peerc".into()],
        )
        .unwrap()
        .unwrap();
    assert_eq!(set.members, vec!["peerc"]);

    let added = store
        .add_room_members(
            &created.id,
            &[" peerD ".into(), "PEERC".into(), "human".into()],
        )
        .unwrap()
        .unwrap();
    assert_eq!(added.members, vec!["peerc", "peerd"]);
    let unchanged = store
        .add_room_members(&created.id, &["human".into(), "peerc".into()])
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.members, added.members);

    let cleared = store
        .set_room_workspace(&created.id, Some("  "), Some(""))
        .unwrap()
        .unwrap();
    assert_eq!(cleared.default_cwd, None);
    assert_eq!(cleared.worktree_id, None);
    assert!(store.set_room_members("missing", &[]).unwrap().is_none());
}

#[test]
fn legacy_empty_members_backfill_and_peer_sessions_use_latest_event() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store
        .ensure_room(Some("room-backfill"), Some("Backfill"))
        .unwrap();

    for (id, peer, session, created_at) in [
        ("m-old", "dsh", Some("session-old"), 100),
        ("m-new", "dsh", Some("session-new"), 300),
        ("m-human", "human", Some("human-session"), 400),
    ] {
        store
            .insert_message(&ChatMessage {
                id: id.into(),
                room_id: room.id.clone(),
                from_peer: peer.into(),
                from_session: session.map(str::to_string),
                content: id.into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at,
                token_usage: None,
            })
            .unwrap();
    }
    store
        .insert_delivery(&DeliveryRecord {
            id: "d-antigravity".into(),
            message_id: "m-old".into(),
            room_id: room.id.clone(),
            from_peer: "dsh".into(),
            target_peer: "antigravity".into(),
            target_session: Some("delivery-session".into()),
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Delivered,
            attempts: 1,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: 1,
            updated_at: 250,
            delivered_at: Some(250),
            lease_until: None,
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    let loaded = store.get_room(&room.id).unwrap().unwrap();
    assert_eq!(loaded.members, vec!["antigravity", "dsh"]);
    assert_eq!(
        loaded.peer_sessions.get("dsh").map(String::as_str),
        Some("session-new")
    );
    assert_eq!(
        loaded.peer_sessions.get("antigravity").map(String::as_str),
        Some("delivery-session")
    );
    assert!(!loaded.peer_sessions.contains_key("human"));

    let listed = store.list_rooms().unwrap();
    assert_eq!(listed[0].members, loaded.members);
    assert_eq!(listed[0].peer_sessions, loaded.peer_sessions);

    let added = store
        .add_room_members(&room.id, &["new-peer".into()])
        .unwrap()
        .unwrap();
    assert_eq!(added.members, vec!["antigravity", "dsh", "new-peer"]);
    assert_eq!(
        added.peer_sessions.get("dsh").map(String::as_str),
        Some("session-new")
    );
}

#[test]
fn room_member_and_workspace_mutations_return_hydrated_legacy_rooms() {
    let store = FlockStore::open_in_memory().unwrap();

    let member_room = store
        .ensure_room(Some("room-set-members"), Some("Members"))
        .unwrap();
    insert_message(
        &store,
        "member-message",
        &member_room.id,
        "@DSH",
        Some("message-session"),
        10,
    );
    insert_delivery(
        &store,
        "member-delivery",
        "member-message",
        &member_room.id,
        "dsh",
        Some("delivery-session"),
        20,
    );
    let updated_members = store
        .set_room_members(&member_room.id, &["@DSH".into()])
        .unwrap()
        .unwrap();
    assert_eq!(updated_members.members, vec!["dsh"]);
    assert_eq!(
        updated_members.peer_sessions.get("dsh").map(String::as_str),
        Some("delivery-session")
    );

    let workspace_room = store
        .ensure_room(Some("room-set-workspace"), Some("Workspace"))
        .unwrap();
    insert_message(
        &store,
        "workspace-message",
        &workspace_room.id,
        "@DSH",
        Some("workspace-session"),
        30,
    );
    let updated_workspace = store
        .set_room_workspace(&workspace_room.id, Some(" /tmp/repo "), Some(" "))
        .unwrap()
        .unwrap();
    assert_eq!(updated_workspace.members, vec!["dsh"]);
    assert_eq!(
        updated_workspace
            .peer_sessions
            .get("dsh")
            .map(String::as_str),
        Some("workspace-session")
    );
    assert_eq!(updated_workspace.default_cwd.as_deref(), Some("/tmp/repo"));
    assert_eq!(updated_workspace.worktree_id, None);
}

#[test]
fn peer_sessions_choose_latest_event_with_deterministic_ties_and_ignore_blank_sessions() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store
        .ensure_room(Some("room-sessions"), Some("Sessions"))
        .unwrap();

    insert_message(
        &store,
        "dsh-message",
        &room.id,
        "@DSH",
        Some("message-newer"),
        110,
    );
    insert_delivery(
        &store,
        "dsh-delivery",
        "dsh-message",
        &room.id,
        "dsh",
        Some("delivery-older"),
        100,
    );

    insert_message(
        &store,
        "ag-message",
        &room.id,
        "antigravity",
        Some("message-older"),
        100,
    );
    insert_delivery(
        &store,
        "ag-delivery",
        "ag-message",
        &room.id,
        "@ANTIGRAVITY",
        Some("delivery-newer"),
        110,
    );

    insert_message(
        &store,
        "grok-message",
        &room.id,
        "@GROK",
        Some("message-tie"),
        200,
    );
    insert_delivery(
        &store,
        "grok-delivery",
        "grok-message",
        &room.id,
        "grok",
        Some("delivery-tie"),
        200,
    );

    insert_message(
        &store,
        "qoder-message",
        &room.id,
        "qoder",
        Some("qoder-valid"),
        300,
    );
    insert_delivery(
        &store,
        "qoder-blank-delivery",
        "qoder-message",
        &room.id,
        "qoder",
        Some("  "),
        400,
    );

    insert_delivery(
        &store,
        "zcode-valid-delivery",
        "qoder-message",
        &room.id,
        "zcode",
        Some("zcode-valid"),
        300,
    );
    insert_message(
        &store,
        "zcode-blank-message",
        &room.id,
        "zcode",
        Some(""),
        400,
    );

    let room = store.get_room(&room.id).unwrap().unwrap();
    assert_eq!(
        room.peer_sessions.get("dsh").map(String::as_str),
        Some("message-newer")
    );
    assert_eq!(
        room.peer_sessions.get("antigravity").map(String::as_str),
        Some("delivery-newer")
    );
    assert_eq!(
        room.peer_sessions.get("grok").map(String::as_str),
        Some("delivery-tie")
    );
    assert_eq!(
        room.peer_sessions.get("qoder").map(String::as_str),
        Some("qoder-valid")
    );
    assert_eq!(
        room.peer_sessions.get("zcode").map(String::as_str),
        Some("zcode-valid")
    );
}

#[test]
fn legacy_rooms_migrate_new_columns_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("flock.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE rooms (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('legacy', 'Legacy', 1, 2);
        CREATE TABLE messages (
            id TEXT PRIMARY KEY,
            room_id TEXT NOT NULL,
            from_peer TEXT NOT NULL,
            from_session TEXT,
            content TEXT NOT NULL,
            reply_to TEXT,
            hop_count INTEGER NOT NULL DEFAULT 0,
            attachments_json TEXT NOT NULL DEFAULT '[]',
            created_at INTEGER NOT NULL
        );
        INSERT INTO messages (id, room_id, from_peer, content, created_at)
        VALUES ('legacy-message', 'legacy', 'dsh', 'hello', 3);",
    )
    .unwrap();
    drop(conn);

    let store = FlockStore::open(dir.path()).unwrap();
    let room = store.get_room("legacy").unwrap().unwrap();
    assert_eq!(room.members, vec!["dsh"]);
    drop(store);

    let store_again = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        store_again.get_room("legacy").unwrap().unwrap().members,
        vec!["dsh"]
    );
    drop(store_again);
    let conn = Connection::open(db_path).unwrap();
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(rooms)")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    for column in ["members_json", "default_cwd", "worktree_id"] {
        assert!(columns.iter().any(|value| value == column));
    }
}

#[test]
fn human_only_stored_members_still_trigger_legacy_backfill() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("flock.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE rooms (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            cloud_opt_in_peers_json TEXT NOT NULL DEFAULT '[]',
            members_json TEXT NOT NULL DEFAULT '[]'
        );
        INSERT INTO rooms (id, title, created_at, updated_at, members_json)
        VALUES ('human-only', 'Human only', 1, 2, '[\"@Human\",\"human\"]');
        CREATE TABLE messages (
            id TEXT PRIMARY KEY,
            room_id TEXT NOT NULL,
            from_peer TEXT NOT NULL,
            from_session TEXT,
            content TEXT NOT NULL,
            reply_to TEXT,
            hop_count INTEGER NOT NULL DEFAULT 0,
            attachments_json TEXT NOT NULL DEFAULT '[]',
            created_at INTEGER NOT NULL
        );
        INSERT INTO messages (id, room_id, from_peer, content, created_at)
        VALUES ('human-only-message', 'human-only', '@DSH', 'hello', 3);
        CREATE TABLE deliveries (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL,
            room_id TEXT NOT NULL,
            from_peer TEXT NOT NULL,
            target_peer TEXT NOT NULL,
            target_session TEXT,
            session_strategy_json TEXT NOT NULL,
            status TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            debounce_until INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            delivered_at INTEGER
        );
        INSERT INTO deliveries (
            id, message_id, room_id, from_peer, target_peer, session_strategy_json,
            status, created_at, updated_at
        ) VALUES ('human-only-delivery', 'human-only-message', 'human-only', 'dsh',
            'antigravity', '{\"kind\":\"auto\"}', '\"queued\"', 3, 4);",
    )
    .unwrap();
    drop(conn);

    let store = FlockStore::open(dir.path()).unwrap();
    let room = store.get_room("human-only").unwrap().unwrap();
    let mut members = room.members;
    members.sort();
    assert_eq!(members, vec!["antigravity", "dsh"]);
}

#[test]
fn worktree_crud_filters_conflicts_and_updates() {
    let store = FlockStore::open_in_memory().unwrap();
    let first = sample_worktree(
        "wt-1",
        "/repo-a",
        "/wt-1",
        Some("room-1"),
        Some("goal-1"),
        10,
    );
    let second = sample_worktree(
        "wt-2",
        "/repo-a",
        "/wt-2",
        Some("room-2"),
        Some("goal-2"),
        20,
    );
    let third = sample_worktree("wt-3", "/repo-b", "/wt-3", None, Some("goal-1"), 30);
    for record in [&first, &second, &third] {
        store.upsert_worktree(record).unwrap();
    }

    assert_eq!(store.get_worktree("wt-1").unwrap(), Some(first.clone()));
    assert_eq!(
        store
            .get_worktree_by_repo_and_name("/repo-a", "wt-2")
            .unwrap(),
        Some(second.clone())
    );
    for (filters, expected) in [
        ((None, None, None), vec!["wt-3", "wt-2", "wt-1"]),
        ((Some("/repo-a"), None, None), vec!["wt-2", "wt-1"]),
        ((None, Some("room-1"), None), vec!["wt-1"]),
        ((None, None, Some("goal-1")), vec!["wt-3", "wt-1"]),
        (
            (Some("/repo-a"), Some("room-1"), Some("goal-1")),
            vec!["wt-1"],
        ),
        ((Some("/repo-b"), Some("room-1"), None), Vec::<&str>::new()),
    ] {
        let actual: Vec<String> = store
            .list_worktrees(filters.0, filters.1, filters.2)
            .unwrap()
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(actual, expected);
    }

    let mut updated = first.clone();
    updated.branch = "updated-branch".into();
    updated.last_used_at = 99;
    store.upsert_worktree(&updated).unwrap();
    assert_eq!(store.get_worktree("wt-1").unwrap().unwrap(), updated);

    let duplicate_path = sample_worktree("wt-other", "/repo-x", "/wt-1", None, None, 1);
    let error = store.upsert_worktree(&duplicate_path).unwrap_err();
    assert!(matches!(error, FlockError::InvalidRequest(_)));

    let mut no_ttl = first.clone();
    no_ttl.id = "wt-no-ttl".into();
    no_ttl.name = "wt-no-ttl".into();
    no_ttl.path = "/wt-no-ttl".into();
    no_ttl.ttl_secs = None;
    store.upsert_worktree(&no_ttl).unwrap();
    assert_eq!(
        store.get_worktree("wt-no-ttl").unwrap().unwrap().ttl_secs,
        None
    );

    for field in ["id", "repo_root", "name", "path"] {
        let mut invalid =
            sample_worktree("wt-invalid", "/repo-invalid", "/wt-invalid", None, None, 1);
        match field {
            "id" => invalid.id = "  ".into(),
            "repo_root" => invalid.repo_root = "\t".into(),
            "name" => invalid.name = "\n".into(),
            "path" => invalid.path = "".into(),
            _ => unreachable!(),
        }
        assert!(matches!(
            store.upsert_worktree(&invalid),
            Err(FlockError::InvalidRequest(_))
        ));
    }

    let mut oversized_ttl = sample_worktree(
        "wt-oversized",
        "/repo-oversized",
        "/wt-oversized",
        None,
        None,
        1,
    );
    oversized_ttl.ttl_secs = Some(i64::MAX as u64 + 1);
    assert!(matches!(
        store.upsert_worktree(&oversized_ttl),
        Err(FlockError::InvalidRequest(_))
    ));

    assert!(store.touch_worktree("wt-2", 100).unwrap());
    assert_eq!(
        store.get_worktree("wt-2").unwrap().unwrap().last_used_at,
        100
    );
    assert!(!store.touch_worktree("missing", 100).unwrap());
    assert!(store.delete_worktree("wt-2").unwrap());
    assert!(!store.delete_worktree("wt-2").unwrap());
}

#[test]
fn multiple_room_links_are_searchable_and_removed_together() {
    let store = FlockStore::open_in_memory().unwrap();
    let wt = sample_worktree("topic", "/project", "/checkout", None, None, 42);
    store.upsert_worktree(&wt).unwrap();
    let link = || {
        store
            .create_room(None, &["peer".into()], Some(&wt.path), Some(&wt.id))
            .unwrap()
    };
    let first = link();
    let second = link();
    for room in [&first, &second] {
        assert_eq!(
            store
                .list_worktrees(None, Some(&room.id), None)
                .unwrap()
                .len(),
            1
        );
    }
    store.delete_room(&first.id).unwrap();
    assert_eq!(
        store
            .get_worktree(&wt.id)
            .unwrap()
            .unwrap()
            .room_id
            .as_ref(),
        Some(&second.id)
    );
    store.delete_worktree(&wt.id).unwrap();
    let remaining = store.get_room(&second.id).unwrap().unwrap();
    assert!(remaining.default_cwd.is_none() && remaining.worktree_id.is_none());
}

#[test]
fn same_repository_name_cannot_resolve_to_multiple_checkouts() {
    let store = FlockStore::open_in_memory().unwrap();
    let a = sample_worktree("one", "/project", "/a", None, None, 42);
    let mut b = sample_worktree("two", "/project", "/b", None, None, 43);
    b.name = a.name.clone();
    store.upsert_worktree(&a).unwrap();
    assert!(store.upsert_worktree(&b).is_err());
}

#[test]
fn busy_session_below_checkout_blocks_collection_until_idle() {
    use flock_core::{RunState, SessionRef};
    let store = FlockStore::open_in_memory().unwrap();
    let wt = sample_worktree("topic", "/project", "/checkout", None, None, 42);
    let mut session: SessionRef = serde_json::from_value(serde_json::json!({
        "peer_id":"worker", "session_id":"other", "workspace_path":"/checkout/subdir", "run_state":"busy"
    })).unwrap();
    store.upsert_session(&session).unwrap();
    assert_eq!(store.worktree_in_use(&wt).unwrap(), Some("active session"));
    session.run_state = RunState::Idle;
    store.upsert_session(&session).unwrap();
    assert_eq!(store.worktree_in_use(&wt).unwrap(), None);
    session.run_state = RunState::WaitingApproval;
    session.workspace_path = Some("/checkout-elsewhere".into());
    store.upsert_session(&session).unwrap();
    assert_eq!(store.worktree_in_use(&wt).unwrap(), None);
}
