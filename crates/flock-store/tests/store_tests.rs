use flock_core::{
    now_unix_ms, ChatMessage, DeliveryRecord, DeliveryStatus, HarnessKind, PeerEndpoint,
    PeerPermissions, PeerProfile, RunState, SessionFilter, SessionRef, SessionStrategy,
};
use flock_store::FlockStore;
use rusqlite::Connection;

#[test]
fn test_peers_sessions_rooms_fts_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    // Default peers seeded + peers.toml written
    let peers = store.list_peers().unwrap();
    assert_eq!(peers.len(), 2);
    assert!(dir.path().join("peers.toml").exists());

    // Custom peer upsert & delete
    let custom = PeerProfile {
        id: "custom-remote".to_string(),
        display_name: "Custom Remote".to_string(),
        harness_kind: HarnessKind::Remote,
        capabilities: vec!["cli".to_string()],
        description: "Custom Remote Peer".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions::default(),
    };
    store.upsert_peer(&custom).unwrap();
    assert!(store.get_peer("custom-remote").unwrap().is_some());
    assert!(store.delete_peer("custom-remote").unwrap());
    assert!(store.get_peer("custom-remote").unwrap().is_none());

    // Kill switch
    assert!(!store.is_paused().unwrap());
    store.set_paused(true).unwrap();
    assert!(store.is_paused().unwrap());

    // Sessions
    store
        .upsert_session(&SessionRef {
            peer_id: "dsh".to_string(),
            session_id: "sess-1".to_string(),
            title: Some("Refactor auth".to_string()),
            workspace_path: Some("/tmp/repo".to_string()),
            run_state: RunState::Busy,
            updated_at: 100,
            summary: None,
        })
        .unwrap();
    assert_eq!(
        store.get_session("dsh", "sess-1").unwrap().unwrap().run_state,
        RunState::Busy
    );

    // Room, message, FTS5 search
    let room = store.ensure_room(Some("room-1"), Some("Auth Room")).unwrap();
    let msg = ChatMessage {
        id: "msg-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("conv-1".to_string()),
        content: "Please inspect the websocket handshake timeout".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: vec![],
        created_at: now_unix_ms(),
    };
    store.insert_message(&msg).unwrap();
    let fts_hits = store.search_messages("handshake", None, 10).unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].message.id, "msg-1");
    assert!(fts_hits[0].snippet.contains("handshake"));

    // Delivery + recovery
    let delivery = DeliveryRecord {
        id: "del-1".to_string(),
        message_id: "msg-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "antigravity".to_string(),
        target_peer: "dsh".to_string(),
        target_session: Some("sess-1".to_string()),
        session_strategy: SessionStrategy::Existing {
            session_id: "sess-1".to_string(),
        },
        status: DeliveryStatus::Debouncing,
        attempts: 0,
        last_error: None,
        debounce_until: Some(now_unix_ms() + 2000),
        next_retry_at: None,
        created_at: now_unix_ms(),
        updated_at: now_unix_ms(),
        delivered_at: None,
    };
    store.insert_delivery(&delivery).unwrap();
    let recovered = store.recover_deliveries_on_boot().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].status, DeliveryStatus::Queued);
    assert_eq!(recovered[0].debounce_until, None);
}

#[test]
fn test_idempotent_schema_migration_on_boot() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("flock.db");

    // Simulate a pre-M1 database without rooms.archived or deliveries.next_retry_at
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE rooms (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO rooms (id, title, created_at, updated_at) VALUES ('r-old', 'Legacy Room', 10, 20);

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
            VALUES ('m-old', 'r-old', 'dsh', 'hello legacy', 20);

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
            INSERT INTO deliveries (id, message_id, room_id, from_peer, target_peer, session_strategy_json, status, created_at, updated_at)
            VALUES ('d-old', 'm-old', 'r-old', 'dsh', 'antigravity', '{"kind":"auto"}', '"queued"', 20, 20);
            "#,
        )
        .unwrap();
    }

    // Boot twice to verify idempotency
    let store = FlockStore::open(dir.path()).unwrap();
    let room = store.get_room("r-old").unwrap().unwrap();
    assert!(!room.archived);
    let delivery = store.get_delivery("d-old").unwrap().unwrap();
    assert_eq!(delivery.next_retry_at, None);
    drop(store);

    let store_again = FlockStore::open(dir.path()).unwrap();
    assert_eq!(store_again.list_rooms().unwrap().len(), 1);
}

#[test]
fn test_list_sessions_filtered_and_limits() {
    let store = FlockStore::open_in_memory().unwrap();

    for i in 0..30 {
        store
            .upsert_session(&SessionRef {
                peer_id: if i % 2 == 0 { "dsh" } else { "antigravity" }.to_string(),
                session_id: format!("sess-{i:02}"),
                title: Some(format!("Task {i}")),
                workspace_path: Some(if i < 5 {
                    "/Users/Admin/www/flock".to_string()
                } else {
                    "/tmp/other_repo".to_string()
                }),
                run_state: if i % 3 == 0 {
                    RunState::Idle
                } else {
                    RunState::Busy
                },
                updated_at: 1000 + i as i64,
                summary: Some(if i == 2 {
                    "Investigate auth token".to_string()
                } else {
                    "Regular work".to_string()
                }),
            })
            .unwrap();
    }

    // Default limit = 25, ordered by updated_at DESC
    let default_list = store
        .list_sessions_filtered(None, &SessionFilter::default())
        .unwrap();
    assert_eq!(default_list.len(), 25);
    assert_eq!(default_list[0].session_id, "sess-29");

    // Max limit = 200 (safe when fewer rows exist)
    let all_list = store
        .list_sessions_filtered(
            None,
            &SessionFilter {
                limit: Some(500),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(all_list.len(), 30);

    // Filter by workspace_path case-insensitive substring/prefix
    let wp_list = store
        .list_sessions_filtered(
            None,
            &SessionFilter {
                workspace_path: Some("admin/www/FLOCK".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(wp_list.len(), 5);

    // Filter by query across title/summary/session_id/workspace_path + peer_id + run_state
    let q_list = store
        .list_sessions_filtered(
            Some("dsh"),
            &SessionFilter {
                query: Some("auth TOKEN".to_string()),
                run_state: Some(RunState::Busy),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_list.len(), 1);
    assert_eq!(q_list[0].session_id, "sess-02");

    // Pagination offset
    let page2 = store
        .list_sessions_filtered(
            None,
            &SessionFilter {
                limit: Some(2),
                offset: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(page2.len(), 2);
    assert_eq!(page2[0].session_id, "sess-28");
    assert_eq!(page2[1].session_id, "sess-27");
}

#[test]
fn test_update_delete_room_and_cjk_search() {
    let store = FlockStore::open_in_memory().unwrap();
    let r1 = store.ensure_room(Some("room-a"), Some("Alpha")).unwrap();
    let r2 = store.ensure_room(Some("room-b"), Some("Beta")).unwrap();
    assert!(!r1.archived);

    let updated = store
        .update_room("room-a", Some("Alpha Renamed"), Some(true))
        .unwrap()
        .unwrap();
    assert_eq!(updated.title, "Alpha Renamed");
    assert!(updated.archived);
    assert!(store
        .update_room("missing", Some("X"), None)
        .unwrap()
        .is_none());

    // Insert English + Chinese messages
    store
        .insert_message(&ChatMessage {
            id: "m1".to_string(),
            room_id: r1.id.clone(),
            from_peer: "dsh".to_string(),
            from_session: None,
            content: "请检查后端数据库迁移逻辑是否幂等".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 100,
        })
        .unwrap();
    store
        .insert_message(&ChatMessage {
            id: "m2".to_string(),
            room_id: r2.id.clone(),
            from_peer: "antigravity".to_string(),
            from_session: None,
            content: "数据库索引优化完成".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 200,
        })
        .unwrap();

    // CJK substring fallback across all rooms
    let hits_all = store.search_messages("数据库", None, 10).unwrap();
    assert_eq!(hits_all.len(), 2);
    assert_eq!(hits_all[0].message.id, "m2");
    assert!(hits_all[0].snippet.contains("数据库"));

    // CJK substring scoped to room-a
    let hits_r1 = store.search_messages("迁移逻辑", Some("room-a"), 10).unwrap();
    assert_eq!(hits_r1.len(), 1);
    assert_eq!(hits_r1[0].message.id, "m1");

    // Delete room-a cascades messages and returns true; second delete returns false
    assert!(store.delete_room("room-a").unwrap());
    assert!(!store.delete_room("room-a").unwrap());
    assert!(store.get_room("room-a").unwrap().is_none());
    assert!(store.get_message("m1").unwrap().is_none());
    assert_eq!(store.search_messages("迁移逻辑", None, 10).unwrap().len(), 0);
}

#[test]
fn test_delivery_retry_scheduling_and_manual_retry() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store.ensure_room(Some("room-retry"), None).unwrap();
    store
        .insert_message(&ChatMessage {
            id: "msg-r".to_string(),
            room_id: room.id.clone(),
            from_peer: "antigravity".to_string(),
            from_session: None,
            content: "retry test".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 100,
        })
        .unwrap();
    store
        .insert_delivery(&DeliveryRecord {
            id: "del-r".to_string(),
            message_id: "msg-r".to_string(),
            room_id: room.id,
            from_peer: "antigravity".to_string(),
            target_peer: "dsh".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Dispatched,
            attempts: 0,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: 100,
            updated_at: 100,
            delivered_at: None,
        })
        .unwrap();

    let scheduled = store
        .schedule_delivery_retry("del-r", 1, "peer offline", 5000)
        .unwrap()
        .unwrap();
    assert_eq!(scheduled.status, DeliveryStatus::Queued);
    assert_eq!(scheduled.attempts, 1);
    assert_eq!(scheduled.last_error.as_deref(), Some("peer offline"));
    assert_eq!(scheduled.next_retry_at, Some(5000));

    // Transition to Failed, then retry_delivery resets to Queued and clears error/next_retry_at
    store
        .update_delivery(
            "del-r",
            DeliveryStatus::Failed,
            None,
            Some(3),
            Some(Some("max retries exceeded")),
            None,
            None,
        )
        .unwrap();

    let retried = store.retry_delivery("del-r").unwrap().unwrap();
    assert_eq!(retried.status, DeliveryStatus::Queued);
    assert_eq!(retried.next_retry_at, None);
    assert_eq!(retried.last_error, None);

    // Missing delivery returns None
    assert!(store
        .schedule_delivery_retry("missing", 1, "err", 100)
        .unwrap()
        .is_none());
    assert!(store.retry_delivery("missing").unwrap().is_none());
}

#[test]
fn test_boot_seeds_missing_default_peers_without_overwriting_existing() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_peers_toml = r#"
[[peers]]
id = "antigravity"
display_name = "My Custom Antigravity"
harness_kind = "antigravity"
capabilities = ["coding", "custom"]
description = "User customized description"

[peers.endpoint]
kind = "local"

[peers.permissions]
can_be_called = false
can_initiate = true
allow_new_session = false
allow_reuse_session = true
max_autonomous_hops = 2
debounce_ms = 5000
max_retries = 1
retry_backoff_ms = 1000
"#;
    std::fs::write(dir.path().join("peers.toml"), legacy_peers_toml).unwrap();

    let store = FlockStore::open(dir.path()).unwrap();
    let peers = store.list_peers().unwrap();
    assert_eq!(peers.len(), 2);

    // Existing user-configured peer must remain intact
    let agy = store.get_peer("antigravity").unwrap().unwrap();
    assert_eq!(agy.display_name, "My Custom Antigravity");
    assert_eq!(agy.description, "User customized description");
    assert!(!agy.permissions.can_be_called);
    assert!(!agy.permissions.allow_new_session);
    assert_eq!(agy.permissions.debounce_ms, 5000);

    // Newly seeded default peer must be present
    assert!(
        store.get_peer("dsh").unwrap().is_some(),
        "expected missing default peer dsh to be seeded"
    );

    // Re-opening must preserve both custom peer and seeded defaults
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_peers().unwrap().len(), 2);
    assert_eq!(
        reopened.get_peer("antigravity").unwrap().unwrap().display_name,
        "My Custom Antigravity"
    );
}

#[test]
fn test_upgrade_boot_prunes_legacy_harnesses_from_toml_and_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("flock.db");

    // Pre-populate legacy SQLite database with removed harnesses, their sessions,
    // a custom Remote peer, and existing rooms/messages/deliveries that must survive.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE peers (
                id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                harness_kind TEXT NOT NULL,
                capabilities_json TEXT NOT NULL,
                description TEXT NOT NULL,
                endpoint_json TEXT NOT NULL,
                permissions_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE sessions (
                peer_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                title TEXT,
                workspace_path TEXT,
                run_state TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                summary TEXT,
                PRIMARY KEY (peer_id, session_id)
            );
            CREATE TABLE rooms (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                archived INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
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
                next_retry_at INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                delivered_at INTEGER
            );

            INSERT INTO peers VALUES
                ('antigravity', 'Antigravity', '"antigravity"', '[]', 'AGY', '{"kind":"local"}', '{}', 100),
                ('dsh', 'DSH Desktop', '"dsh_desktop"', '[]', 'DSH', '{"kind":"local"}', '{}', 100),
                ('claude', 'Claude Code', '"claude_code"', '[]', 'Legacy Claude', '{"kind":"local"}', '{}', 100),
                ('codex', 'Codex', '"codex"', '[]', 'Legacy Codex', '{"kind":"local"}', '{}', 100),
                ('opencode', 'OpenCode', '"open_code"', '[]', 'Legacy OpenCode', '{"kind":"local"}', '{}', 100),
                ('gemini', 'Gemini CLI', '"gemini_cli"', '[]', 'Legacy Gemini', '{"kind":"local"}', '{}', 100),
                ('custom-codex', 'Custom Codex', '"Codex"', '[]', 'Legacy Custom Kind', '{"kind":"local"}', '{}', 100),
                ('partner-remote', 'Partner Remote', '"remote"', '["coding"]', 'Keep me', '{"kind":"remote","url":"http://10.0.0.2:47200"}', '{}', 100);

            INSERT INTO sessions VALUES
                ('dsh', 'dsh-s1', 'DSH work', '/repo', '"idle"', 100, NULL),
                ('claude', 'claude-s1', 'Old Claude', '/repo', '"idle"', 100, NULL),
                ('codex', 'codex-s1', 'Old Codex', '/repo', '"idle"', 100, NULL),
                ('opencode', 'oc-s1', 'Old OpenCode', '/repo', '"idle"', 100, NULL),
                ('gemini', 'gem-s1', 'Old Gemini', '/repo', '"idle"', 100, NULL),
                ('custom-codex', 'cc-s1', 'Old Custom', '/repo', '"idle"', 100, NULL);

            INSERT INTO rooms VALUES ('r-legacy', 'History Room', 0, 10, 20);
            INSERT INTO messages VALUES ('m-legacy', 'r-legacy', 'claude', 'claude-s1', 'historical message', NULL, 0, '[]', 20);
            INSERT INTO deliveries VALUES ('d-legacy', 'm-legacy', 'r-legacy', 'dsh', 'claude', NULL, '{"kind":"auto"}', '"delivered"', 1, NULL, NULL, NULL, 20, 20, 20);
            "#,
        )
        .unwrap();
    }

    // Legacy peers.toml containing removed harness variants + a custom remote peer
    let legacy_toml = r#"
[[peers]]
id = "antigravity"
display_name = "My Antigravity"
harness_kind = "antigravity"
description = "Customized AGY"

[peers.endpoint]
kind = "local"

[[peers]]
id = "claude"
display_name = "Claude Code"
harness_kind = "claude_code"
description = "Legacy"

[peers.endpoint]
kind = "local"

[[peers]]
id = "codex"
display_name = "Codex"
harness_kind = "codex"
description = "Legacy"

[peers.endpoint]
kind = "local"

[[peers]]
id = "opencode"
display_name = "OpenCode"
harness_kind = "open_code"
description = "Legacy"

[peers.endpoint]
kind = "local"

[[peers]]
id = "gemini"
display_name = "Gemini CLI"
harness_kind = "gemini_cli"
description = "Legacy"

[peers.endpoint]
kind = "local"

[[peers]]
id = "partner-remote"
display_name = "Partner Remote"
harness_kind = "remote"
capabilities = ["coding"]
description = "Keep me"

[peers.endpoint]
kind = "remote"
url = "http://10.0.0.2:47200"
"#;
    std::fs::write(dir.path().join("peers.toml"), legacy_toml).unwrap();

    // Boot must succeed without crashing and prune all legacy built-in peers & sessions
    let store = FlockStore::open(dir.path()).unwrap();
    let mut peer_ids: Vec<String> = store.list_peers().unwrap().into_iter().map(|p| p.id).collect();
    peer_ids.sort();
    assert_eq!(peer_ids, vec!["antigravity", "dsh", "partner-remote"]);

    // Customized Antigravity and Remote peer preserved
    assert_eq!(
        store.get_peer("antigravity").unwrap().unwrap().display_name,
        "My Antigravity"
    );
    assert_eq!(
        store.get_peer("partner-remote").unwrap().unwrap().harness_kind,
        HarnessKind::Remote
    );

    // No zombie legacy peers or sessions remain
    for removed in ["claude", "codex", "opencode", "gemini", "custom-codex"] {
        assert!(store.get_peer(removed).unwrap().is_none());
        assert!(store.list_sessions(Some(removed)).unwrap().is_empty());
    }
    assert_eq!(store.list_sessions(Some("dsh")).unwrap().len(), 1);

    // Rooms, messages, and deliveries are preserved intact
    assert!(store.get_room("r-legacy").unwrap().is_some());
    assert!(store.get_message("m-legacy").unwrap().is_some());
    assert!(store.get_delivery("d-legacy").unwrap().is_some());

    // Rewritten peers.toml must parse strictly with only surviving peers
    let rewritten = std::fs::read_to_string(dir.path().join("peers.toml")).unwrap();
    assert!(!rewritten.contains("claude_code"));
    assert!(!rewritten.contains("codex"));
    assert!(!rewritten.contains("open_code"));
    assert!(!rewritten.contains("gemini_cli"));

    // Second boot is idempotent
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_peers().unwrap().len(), 3);
}
