use flock_core::{
    now_unix_ms, ChatMessage, DeliveryRecord, DeliveryStatus, PeerEndpoint, PeerPermissions,
    PeerProfile, HarnessKind, RunState, SessionRef, SessionStrategy,
};
use flock_store::FlockStore;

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
        id: "claude".to_string(),
        display_name: "Claude Code".to_string(),
        harness_kind: HarnessKind::ClaudeCode,
        capabilities: vec!["cli".to_string()],
        description: "Claude CLI".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions::default(),
    };
    store.upsert_peer(&custom).unwrap();
    assert!(store.get_peer("claude").unwrap().is_some());
    assert!(store.delete_peer("claude").unwrap());
    assert!(store.get_peer("claude").unwrap().is_none());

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
    let fts_hits = store.search_messages("handshake", 10).unwrap();
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].id, "msg-1");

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
