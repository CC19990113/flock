use flock_core::{
    now_unix_ms, ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind,
    PeerEndpoint, PeerPermissions, PeerProfile, RunState, SessionFilter, SessionRef,
    SessionStrategy,
};
use flock_store::FlockStore;
use rusqlite::Connection;

#[test]
fn test_peers_sessions_rooms_fts_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    // Default peers seeded + peers.toml written
    let peers = store.list_peers().unwrap();
    assert_eq!(peers.len(), 10);
    assert!(dir.path().join("peers.toml").exists());

    // Custom peer upsert & delete
    let custom = PeerProfile {
        id: "custom-remote".to_string(),
        display_name: "Custom Remote".to_string(),
        aliases: Vec::new(),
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
        
            stalled: false,
            busy_since: None,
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
        token_usage: None,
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
        
            fallback_to_new: false,
        },
        status: DeliveryStatus::Debouncing,
        attempts: 0,
        last_error: None,
        debounce_until: Some(now_unix_ms() + 2000),
        next_retry_at: None,
        created_at: now_unix_ms(),
        updated_at: now_unix_ms(),
        delivered_at: None,
        lease_until: None,
    
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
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
            
                stalled: false,
                busy_since: None,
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
            token_usage: None,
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
            token_usage: None,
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
            token_usage: None,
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
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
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
    assert_eq!(peers.len(), 10);

    // Existing user-configured peer must remain intact
    let agy = store.get_peer("antigravity").unwrap().unwrap();
    assert_eq!(agy.display_name, "My Custom Antigravity");
    assert_eq!(agy.description, "User customized description");
    assert!(!agy.permissions.can_be_called);
    assert!(!agy.permissions.allow_new_session);
    assert_eq!(agy.permissions.debounce_ms, 5000);

    // Newly seeded default peers must be present
    assert!(
        store.get_peer("dsh").unwrap().is_some(),
        "expected missing default peer dsh to be seeded"
    );
    assert!(
        store.get_peer("chatgpt").unwrap().is_some(),
        "expected missing default peer chatgpt to be seeded"
    );
    let claude = store
        .get_peer("claude")
        .unwrap()
        .expect("expected missing default peer claude to be seeded");
    assert_eq!(claude.harness_kind, HarnessKind::Claude);
    assert_eq!(
        claude.permissions.dispatch_preference,
        DispatchPreference::AppFirst
    );
    let grok = store
        .get_peer("grok")
        .unwrap()
        .expect("expected missing default peer grok to be seeded");
    assert_eq!(grok.display_name, "Grok Build");
    assert_eq!(grok.harness_kind, HarnessKind::Grok);
    assert_eq!(
        grok.permissions.dispatch_preference,
        DispatchPreference::AppFirst
    );

    // Re-opening must preserve both custom peer and seeded defaults
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_peers().unwrap().len(), 10);
    let zcode = reopened.get_peer("zcode").unwrap().expect("expected zcode default peer");
    assert_eq!(zcode.display_name, "ZCode");
    assert_eq!(zcode.aliases, vec!["zc".to_string()]);
    assert_eq!(zcode.harness_kind, HarnessKind::ZCode);
    assert_eq!(
        reopened.resolve_peer("zc").unwrap().map(|p| p.id),
        Some("zcode".to_string())
    );
    let qoder = reopened.get_peer("qoder").unwrap().expect("expected qoder default peer");
    assert_eq!(qoder.display_name, "Qoder");
    assert_eq!(qoder.aliases, vec!["qodercli".to_string()]);
    assert_eq!(qoder.harness_kind, HarnessKind::Qoder);
    assert_eq!(
        reopened.resolve_peer("qodercli").unwrap().map(|p| p.id),
        Some("qoder".to_string())
    );
    let kimi = reopened.get_peer("kimi").unwrap().expect("expected kimi default peer");
    assert_eq!(kimi.display_name, "Kimi Code");
    assert_eq!(kimi.aliases, vec!["kimi-code".to_string()]);
    assert_eq!(kimi.harness_kind, HarnessKind::Kimi);
    assert_eq!(
        reopened.resolve_peer("kimi-code").unwrap().map(|p| p.id),
        Some("kimi".to_string())
    );
    let pi = reopened.get_peer("pi").unwrap().expect("expected pi default peer");
    assert_eq!(pi.display_name, "Pi");
    assert_eq!(
        pi.aliases,
        vec![
            "pi-code".to_string(),
            "pi-agent".to_string(),
            "pi-coding-agent".to_string(),
        ]
    );
    assert_eq!(pi.harness_kind, HarnessKind::Pi);
    assert_eq!(
        reopened.resolve_peer("pi-coding-agent").unwrap().map(|p| p.id),
        Some("pi".to_string())
    );
    assert_eq!(
        reopened.get_peer("antigravity").unwrap().unwrap().display_name,
        "My Custom Antigravity"
    );
}

#[test]
fn test_boot_loads_custom_remote_peer_from_toml() {
    let dir = tempfile::tempdir().unwrap();
    let custom_toml = r#"
[[peers]]
id = "antigravity"
display_name = "My Antigravity"
harness_kind = "antigravity"
description = "Customized AGY"

[peers.endpoint]
kind = "local"

[[peers]]
id = "partner-remote"
display_name = "Partner Remote"
harness_kind = "remote"
capabilities = ["coding"]
description = "Remote collaborator"

[peers.endpoint]
kind = "remote"
url = "http://10.0.0.2:47200"
"#;
    std::fs::write(dir.path().join("peers.toml"), custom_toml).unwrap();

    let store = FlockStore::open(dir.path()).unwrap();
    let mut peer_ids: Vec<String> = store.list_peers().unwrap().into_iter().map(|p| p.id).collect();
    peer_ids.sort();
    assert_eq!(
        peer_ids,
        vec![
            "antigravity",
            "chatgpt",
            "claude",
            "codebuddy_cn",
            "dsh",
            "grok",
            "kimi",
            "partner-remote",
            "pi",
            "qoder",
            "zcode",
        ]
    );

    assert_eq!(
        store.get_peer("antigravity").unwrap().unwrap().display_name,
        "My Antigravity"
    );
    assert_eq!(
        store.get_peer("partner-remote").unwrap().unwrap().harness_kind,
        HarnessKind::Remote
    );

    // Second boot is idempotent
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_peers().unwrap().len(), 11);
}

#[test]
fn test_boot_prunes_deprecated_cli_peers_from_toml_and_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_toml = r#"
[[peers]]
id = "codebuddy_cn"
display_name = "Custom CodeBuddy CN"
harness_kind = "codebuddy_cn"
description = "Kept bidirectional CodeBuddy CN"

[[peers]]
id = "workbuddy"
display_name = "Removed WorkBuddy"
harness_kind = "workbuddy"
description = "Removed pull-inbox peer"

[[peers]]
id = "workbuddy_ai"
display_name = "Removed WorkBuddy AI"
harness_kind = "workbuddy_ai"
description = "Removed pull-inbox peer"

[[peers]]
id = "codebuddy"
display_name = "Removed CodeBuddy Intl"
harness_kind = "codebuddy"
description = "Removed pull-inbox peer"

[[peers]]
id = "trae"
display_name = "Removed Trae"
harness_kind = "trae"
description = "Removed pull-inbox peer"

[[peers]]
id = "trae_cn"
display_name = "Removed Trae CN"
harness_kind = "trae_cn"
description = "Removed pull-inbox peer"

[[peers]]
id = "workbuddy_cli"
display_name = "WorkBuddy CLI"
harness_kind = "workbuddy_cli"
description = "Deprecated CLI peer"

[[peers]]
id = "workbuddy_ai_cli"
display_name = "WorkBuddy AI CLI"
harness_kind = "workbuddy_ai_cli"
description = "Deprecated CLI peer"

[[peers]]
id = "codebuddy_cn_cli"
display_name = "CodeBuddy CN CLI"
harness_kind = "codebuddy_cn_cli"
description = "Deprecated CLI peer"

[[peers]]
id = "codebuddy_cli"
display_name = "CodeBuddy CLI"
harness_kind = "codebuddy_cli"
description = "Deprecated CLI peer"
"#;
    let toml_path = dir.path().join("peers.toml");
    std::fs::write(&toml_path, legacy_toml).unwrap();

    // Opening prunes deprecated pull-inbox & *_cli peers while keeping custom bidirectional peers
    {
        let store = FlockStore::open(dir.path()).unwrap();
        let mut peer_ids: Vec<String> = store.list_peers().unwrap().into_iter().map(|p| p.id).collect();
        peer_ids.sort();
        assert_eq!(
            peer_ids,
            vec![
                "antigravity",
                "chatgpt",
                "claude",
                "codebuddy_cn",
                "dsh",
                "grok",
                "kimi",
                "pi",
                "qoder",
                "zcode",
            ]
        );
        assert_eq!(
            store.get_peer("codebuddy_cn").unwrap().unwrap().display_name,
            "Custom CodeBuddy CN"
        );
    }

    // Rewritten peers.toml must not contain deprecated peers
    let rewritten = std::fs::read_to_string(&toml_path).unwrap();
    for deprecated in [
        "\"workbuddy\"",
        "\"workbuddy_ai\"",
        "\"codebuddy\"",
        "\"trae\"",
        "\"trae_cn\"",
        "workbuddy_cli",
        "workbuddy_ai_cli",
        "codebuddy_cn_cli",
        "codebuddy_cli",
    ] {
        assert!(
            !rewritten.contains(deprecated),
            "expected {deprecated} to be pruned from peers.toml"
        );
    }

    // Re-insert deprecated rows directly into SQLite and re-open without them in peers.toml
    {
        let conn = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
        conn.execute(
            "INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES ('codebuddy_cn_cli', 'CodeBuddy CN CLI', '\"codebuddy_cn_cli\"', '[]', 'legacy', '{\"kind\":\"local\"}', '{}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES ('workbuddy', 'WorkBuddy', '\"workbuddy\"', '[]', 'legacy', '{\"kind\":\"local\"}', '{}', 0)",
            [],
        )
        .unwrap();
    }
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_peers().unwrap().len(), 10);
    let zcode = reopened.get_peer("zcode").unwrap().expect("expected zcode default peer");
    assert_eq!(zcode.display_name, "ZCode");
    assert_eq!(zcode.aliases, vec!["zc".to_string()]);
    assert_eq!(zcode.harness_kind, HarnessKind::ZCode);
    assert_eq!(
        reopened.resolve_peer("zc").unwrap().map(|p| p.id),
        Some("zcode".to_string())
    );
    assert!(reopened.get_peer("codebuddy_cn_cli").unwrap().is_none());
    assert!(reopened.get_peer("workbuddy").unwrap().is_none());
}

#[test]
fn peer_aliases_persist_migrate_resolve_and_reject_conflicts() {
    let dir = tempfile::tempdir().unwrap();

    // Simulate a legacy DB missing `aliases_json` and no peers.toml yet.
    {
        let conn = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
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
            INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
            VALUES ('claude', 'Claude', '"claude"', '[]', 'legacy', '{"kind":"local"}', '{}', 1);
            "#,
        )
        .unwrap();
    }

    let store = FlockStore::open(dir.path()).unwrap();
    let mut claude = store.get_peer("claude").unwrap().unwrap();
    assert!(claude.aliases.is_empty());

    // Normalize and persist custom aliases
    claude.aliases = vec![" @CC ".to_string(), "ClaudeCode".to_string()];
    store.upsert_peer(&claude).unwrap();

    let resolved = store.resolve_peer("@ClaudeCode").unwrap().unwrap();
    assert_eq!(resolved.id, "claude");
    assert_eq!(store.resolve_peer("cc").unwrap().unwrap().id, "claude");
    assert_eq!(store.resolve_peer("CLAUDE").unwrap().unwrap().id, "claude");

    // Conflicting alias rejected
    let mut grok = store.get_peer("grok").unwrap().unwrap();
    grok.aliases = vec!["cc".to_string()];
    assert!(store.upsert_peer(&grok).is_err());

    // Reopen from disk to confirm TOML + SQLite persistence
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        reopened.resolve_peer("claudecode").unwrap().unwrap().id,
        "claude"
    );
}

#[test]
fn test_boot_prunes_legacy_gemini_cli_opencode_and_unknown_harness_kinds() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_toml = r#"
[[peers]]
id = "gemini_cli"
display_name = "Gemini CLI"
harness_kind = "gemini_cli"
description = "Legacy removed Gemini CLI peer"

[[peers]]
id = "open_code"
display_name = "OpenCode"
harness_kind = "open_code"
description = "Legacy removed OpenCode peer"

[[peers]]
id = "custom_unknown_old"
display_name = "Removed Legacy CLI"
harness_kind = "legacy_removed_cli"
description = "Arbitrary removed unknown harness_kind"

[[peers]]
id = "remote_box"
display_name = "Remote Box"
harness_kind = "remote"
description = "Legitimate custom remote peer"

[peers.endpoint]
kind = "remote"
url = "http://127.0.0.1:47299"
"#;
    let toml_path = dir.path().join("peers.toml");
    std::fs::write(&toml_path, legacy_toml).unwrap();

    // Opening must succeed without failing on `unknown variant 'gemini_cli'`,
    // prune all removed/unknown entries, and preserve the legitimate remote peer + 10 defaults.
    {
        let store = FlockStore::open(dir.path()).unwrap();
        let peers = store.list_peers().unwrap();
        assert_eq!(peers.len(), flock_core::default_peers().len() + 1);
        assert!(store.get_peer("gemini_cli").unwrap().is_none());
        assert!(store.get_peer("open_code").unwrap().is_none());
        assert!(store.get_peer("custom_unknown_old").unwrap().is_none());
        let remote = store.get_peer("remote_box").unwrap().expect("remote_box preserved");
        assert_eq!(remote.harness_kind, HarnessKind::Remote);
    }

    let rewritten = std::fs::read_to_string(&toml_path).unwrap();
    for removed in ["gemini_cli", "open_code", "custom_unknown_old", "legacy_removed_cli"] {
        assert!(
            !rewritten.contains(removed),
            "expected {removed} to be pruned from peers.toml"
        );
    }
    assert!(rewritten.contains("remote_box"));

    // Re-insert removed / unknown rows directly into SQLite and reopen without them in peers.toml
    {
        let conn = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
        conn.execute(
            "INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES ('gemini_cli', 'Gemini CLI', '\"gemini_cli\"', '[]', 'legacy', '{\"kind\":\"local\"}', '{}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES ('open_code', 'OpenCode', '\"open_code\"', '[]', 'legacy', '{\"kind\":\"local\"}', '{}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO peers (id, display_name, harness_kind, capabilities_json, description, endpoint_json, permissions_json, updated_at)
             VALUES ('ghost_old', 'Ghost Old', '\"some_old_cli\"', '[]', 'legacy', '{\"kind\":\"local\"}', '{}', 0)",
            [],
        )
        .unwrap();
    }

    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        reopened.list_peers().unwrap().len(),
        flock_core::default_peers().len() + 1
    );
    assert!(reopened.get_peer("gemini_cli").unwrap().is_none());
    assert!(reopened.get_peer("open_code").unwrap().is_none());
    assert!(reopened.get_peer("ghost_old").unwrap().is_none());
    assert_eq!(
        reopened.get_peer("remote_box").unwrap().unwrap().harness_kind,
        HarnessKind::Remote
    );
}

#[test]
fn cloud_pull_opt_in_claim_lease_reclaim_boot_recovery_and_idempotent_ack() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    let cloud_peer = PeerProfile {
        id: "muse".to_string(),
        display_name: "Muse Cloud".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Cloud,
        capabilities: vec!["chat".to_string()],
        description: "Cloud pull peer".to_string(),
        endpoint: PeerEndpoint::CloudPull {
            node_id: Some("muse".to_string()),
            token_id: None,
        },
        permissions: PeerPermissions {
            can_be_called: false,
            ..PeerPermissions::default()
        },
    };
    store.upsert_peer(&cloud_peer).unwrap();

    let room = store.ensure_room(Some("room-cloud-1"), Some("Cloud Room")).unwrap();
    assert!(room.cloud_opt_in_peers.is_empty());

    let msg = ChatMessage {
        id: "msg-c1".to_string(),
        room_id: room.id.clone(),
        from_peer: "antigravity".to_string(),
        from_session: Some("agy-s1".to_string()),
        content: "hello cloud".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1_000,
        token_usage: None,
    };
    store.insert_message(&msg).unwrap();
    store
        .insert_delivery(&DeliveryRecord {
            id: "del-c1".to_string(),
            message_id: msg.id.clone(),
            room_id: room.id.clone(),
            from_peer: "antigravity".to_string(),
            target_peer: "muse".to_string(),
            target_session: None,
            session_strategy: SessionStrategy::Auto,
            status: DeliveryStatus::Queued,
            attempts: 0,
            last_error: None,
            debounce_until: None,
            next_retry_at: None,
            created_at: 1_000,
            updated_at: 1_000,
            delivered_at: None,
            lease_until: None,
        
            wait_reason: None,
            remote_delivery_id: None,
            remote_status: None,
            remote_wait_reason: None,
            model: None,
        })
        .unwrap();

    // Without room opt-in, claim returns empty
    assert!(store
        .claim_cloud_inbox_deliveries("muse", 10, 30_000, 2_000)
        .unwrap()
        .is_empty());

    // Opt in room for "muse", persists across reopen
    let opted = store
        .set_room_cloud_opt_in_peers(&room.id, &["muse".to_string(), "muse".to_string()])
        .unwrap()
        .unwrap();
    assert_eq!(opted.cloud_opt_in_peers, vec!["muse".to_string()]);
    drop(store);

    let store = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        store.get_room(&room.id).unwrap().unwrap().cloud_opt_in_peers,
        vec!["muse".to_string()]
    );
    assert_eq!(
        store.get_peer("muse").unwrap().unwrap().harness_kind,
        HarnessKind::Cloud
    );

    // Claim transitions to Dispatched + lease_until, unacked count = 1
    let claimed = store
        .claim_cloud_inbox_deliveries("muse", 10, 5_000, 10_000)
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].0.id, "del-c1");
    assert_eq!(claimed[0].0.status, DeliveryStatus::Dispatched);
    assert_eq!(claimed[0].0.attempts, 1);
    assert_eq!(claimed[0].0.lease_until, Some(15_000));
    assert_eq!(store.count_unacked_deliveries(Some("muse")).unwrap(), 1);

    // Re-claiming before lease expiry returns empty
    assert!(store
        .claim_cloud_inbox_deliveries("muse", 10, 5_000, 14_999)
        .unwrap()
        .is_empty());

    // At/after lease expiry, reclaim rolls back to Queued and re-claim increments attempts with same delivery.id
    let reclaimed_claim = store
        .claim_cloud_inbox_deliveries("muse", 10, 5_000, 15_000)
        .unwrap();
    assert_eq!(reclaimed_claim.len(), 1);
    assert_eq!(reclaimed_claim[0].0.id, "del-c1");
    assert_eq!(reclaimed_claim[0].0.attempts, 2);
    assert_eq!(reclaimed_claim[0].0.lease_until, Some(20_000));

    // Boot recovery rolls Dispatched back to Queued and clears lease_until
    let recovered = store.recover_deliveries_on_boot().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].status, DeliveryStatus::Queued);
    assert_eq!(recovered[0].lease_until, None);
    assert_eq!(store.count_unacked_deliveries(Some("muse")).unwrap(), 0);

    // Re-claim then ack idempotently; wrong target_peer rejected
    let _ = store
        .claim_cloud_inbox_deliveries("muse", 10, 5_000, 21_000)
        .unwrap();
    assert!(matches!(
        store.ack_cloud_deliveries("other-bot", &["del-c1".to_string()], 22_000),
        Err(flock_core::FlockError::PermissionDenied(_))
    ));
    let ack1 = store
        .ack_cloud_deliveries("muse", &["del-c1".to_string()], 22_000)
        .unwrap();
    assert_eq!(ack1.acked_ids, vec!["del-c1".to_string()]);
    assert!(ack1.already_delivered_ids.is_empty());
    assert_eq!(store.count_unacked_deliveries(Some("muse")).unwrap(), 0);

    // Idempotent second ack does not fail or overwrite delivered_at
    let ack2 = store
        .ack_cloud_deliveries("muse", &["del-c1".to_string()], 99_000)
        .unwrap();
    assert!(ack2.acked_ids.is_empty());
    assert_eq!(ack2.already_delivered_ids, vec!["del-c1".to_string()]);
    assert_eq!(store.get_delivery("del-c1").unwrap().unwrap().delivered_at, Some(22_000));
}

#[test]
fn idle_sleep_config_defaults_and_persists_and_empty_lease_short_circuits() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();

    // Default is 30 minutes
    assert_eq!(
        store.get_idle_sleep_minutes().unwrap(),
        flock_core::DEFAULT_IDLE_SLEEP_MINUTES
    );
    assert_eq!(flock_core::DEFAULT_IDLE_SLEEP_MINUTES, 30);

    // Explicit 0 disables auto-sleep and persists across reads
    store.set_idle_sleep_minutes(0).unwrap();
    assert_eq!(store.get_idle_sleep_minutes().unwrap(), 0);

    // Update to 60 minutes
    store.set_idle_sleep_minutes(60).unwrap();
    assert_eq!(store.get_idle_sleep_minutes().unwrap(), 60);

    // Empty deliveries table short-circuits lease reclaim cleanly
    assert!(store.reclaim_expired_cloud_leases(123_456).unwrap().is_empty());
    assert_eq!(store.earliest_active_cloud_lease_until().unwrap(), None);
    assert!(!store.has_active_goals_or_tasks().unwrap());

    // WAL truncate checkpoint succeeds
    store.checkpoint_wal_truncate().unwrap();
}

#[test]
fn delivery_wait_reason_remote_waiting_and_session_stalled_roundtrip() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let room = store.ensure_room(Some("room-rw"), Some("Remote wait")).unwrap();
    let msg = ChatMessage {
        id: "msg-rw-1".to_string(),
        room_id: room.id.clone(),
        from_peer: "dsh".to_string(),
        from_session: Some("s-dsh".to_string()),
        content: "ping".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: 1000,
        token_usage: None,
    };
    store.insert_message(&msg).unwrap();

    // Session stalled + busy_since persist
    let sess = SessionRef {
        peer_id: "antigravity".to_string(),
        session_id: "c31cfe61".to_string(),
        title: Some("Test".to_string()),
        workspace_path: Some("/tmp/ws".to_string()),
        run_state: RunState::Busy,
        updated_at: 100,
        summary: None,
        stalled: true,
        busy_since: Some(50),
    };
    store.upsert_session(&sess).unwrap();
    let loaded_sess = store.get_session("antigravity", "c31cfe61").unwrap().unwrap();
    assert!(loaded_sess.stalled);
    assert_eq!(loaded_sess.busy_since, Some(50));

    // Insert local delivery and mark origin meta + wait_reason
    let del = DeliveryRecord {
        id: "del-rw-1".to_string(),
        message_id: msg.id.clone(),
        room_id: room.id.clone(),
        from_peer: "dsh".to_string(),
        target_peer: "win:antigravity".to_string(),
        target_session: Some("f52e1d5e".to_string()),
        session_strategy: SessionStrategy::Existing {
            session_id: "f52e1d5e".to_string(),
            fallback_to_new: false,
        },
        status: DeliveryStatus::Dispatched,
        attempts: 1,
        last_error: None,
        debounce_until: None,
        created_at: 1000,
        updated_at: 1000,
        delivered_at: None,
        next_retry_at: None,
        lease_until: None,
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
    };
    store.insert_delivery(&del).unwrap();
    store
        .set_delivery_origin_meta(&del.id, "hub-1", "orig-del-1", "orig-room-1")
        .unwrap();
    assert_eq!(
        store.get_delivery_origin_meta(&del.id).unwrap(),
        Some((
            "hub-1".to_string(),
            "orig-del-1".to_string(),
            "orig-room-1".to_string()
        ))
    );

    let rw = store
        .set_delivery_remote_waiting(
            &del.id,
            Some("f52e1d5e"),
            "remote-del-9",
            DeliveryStatus::WaitingIdle,
            Some("app_only_no_waiter: idle without listener"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(rw.status, DeliveryStatus::RemoteWaiting);
    assert_eq!(rw.remote_delivery_id.as_deref(), Some("remote-del-9"));
    assert_eq!(rw.remote_status, Some(DeliveryStatus::WaitingIdle));
    assert_eq!(
        rw.wait_reason.as_deref(),
        Some("app_only_no_waiter: idle without listener")
    );
    assert_eq!(store.count_remote_waiting_deliveries(None).unwrap(), 1);
    assert_eq!(
        store
            .count_remote_waiting_deliveries(Some("win:antigravity"))
            .unwrap(),
        1
    );

    // RemoteWaiting must NEVER enter list_pending_deliveries or be reset by recover_deliveries_on_boot
    assert!(store.list_pending_deliveries().unwrap().is_empty());
    assert!(store.recover_deliveries_on_boot().unwrap().is_empty());
    assert_eq!(
        store.get_delivery(&del.id).unwrap().unwrap().status,
        DeliveryStatus::RemoteWaiting
    );

    // Filtered & blocked queries DO include RemoteWaiting
    assert_eq!(store.list_blocked_deliveries(10).unwrap().len(), 1);
    assert_eq!(
        store
            .list_deliveries_filtered(None, Some("win:antigravity"), Some(&room.id), true, 10)
            .unwrap()
            .len(),
        1
    );

    // Remote callback transitions RemoteWaiting -> Delivered; subsequent stale update is ignored
    let done = store
        .apply_remote_delivery_status(
            &del.id,
            "remote-del-9",
            DeliveryStatus::Delivered,
            Some("new-sess-1"),
            None,
            None,
        )
        .unwrap()
        .unwrap();
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert_eq!(done.target_session.as_deref(), Some("new-sess-1"));
    assert!(done.delivered_at.is_some());
    assert_eq!(done.wait_reason, None);
    assert!(
        store
            .apply_remote_delivery_status(
                &del.id,
                "remote-del-9",
                DeliveryStatus::Failed,
                None,
                Some("late fail"),
                Some("late fail"),
            )
            .unwrap()
            .is_none()
    );
}
