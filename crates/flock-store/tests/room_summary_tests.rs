use flock_core::{ChatMessage, FlockError};
use flock_store::FlockStore;

fn evidence(store: &FlockStore, room: &str, id: &str) {
    store
        .insert_message(&ChatMessage {
            id: id.into(),
            room_id: room.into(),
            from_peer: "chatgpt".into(),
            from_session: None,
            content: "Evidence".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 1,
            token_usage: None,
        })
        .unwrap();
}

#[test]
fn summary_persists_and_clear_keeps_revision_to_reject_stale_writers() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let room = store
        .create_room(None, &["chatgpt".into()], None, None)
        .unwrap();
    assert!(room.summary.is_none());
    evidence(&store, &room.id, "source");
    let published = store
        .publish_room_summary(&room.id, "chatgpt", " Agreed result ", Some("source"), None)
        .unwrap();
    let summary = published.summary.as_ref().unwrap();
    assert_eq!(summary.content, "Agreed result");
    assert_eq!(summary.updated_by, "chatgpt");
    assert_eq!(summary.source_message_id.as_deref(), Some("source"));
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    assert_eq!(store.get_room(&room.id).unwrap().unwrap(), published);
    let cleared = store
        .publish_room_summary(&room.id, "human", "", None, Some(&summary.revision))
        .unwrap();
    let clear = cleared.summary.unwrap();
    assert!(clear.content.is_empty());
    assert_ne!(clear.revision, summary.revision);
    for revision in [None, Some(summary.revision.as_str())] {
        assert!(matches!(
            store.publish_room_summary(&room.id, "chatgpt", "stale", None, revision),
            Err(FlockError::InvalidRequest(_))
        ));
    }
    let next = store
        .publish_room_summary(&room.id, "chatgpt", "fresh", None, Some(&clear.revision))
        .unwrap();
    assert_eq!(next.summary.unwrap().content, "fresh");
}

#[test]
fn summary_rejects_nonmembers_cross_room_evidence_and_oversize_without_mutation() {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store
        .create_room(None, &["chatgpt".into()], None, None)
        .unwrap();
    let other = store
        .create_room(None, &["antigravity".into()], None, None)
        .unwrap();
    evidence(&store, &other.id, "foreign");
    assert!(matches!(
        store.publish_room_summary(&room.id, "antigravity", "x", None, None),
        Err(FlockError::PermissionDenied(_))
    ));
    assert!(matches!(
        store.publish_room_summary(&room.id, "chatgpt", "x", Some("foreign"), None),
        Err(FlockError::InvalidRequest(_))
    ));
    assert!(matches!(
        store.publish_room_summary(&room.id, "chatgpt", &"x".repeat(32001), None, None),
        Err(FlockError::InvalidRequest(_))
    ));
    assert_eq!(store.get_room(&room.id).unwrap().unwrap(), room);
}

#[test]
fn legacy_rooms_gain_an_empty_summary_and_migration_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let room = store
        .create_room(Some("Legacy"), &["chatgpt".into()], None, None)
        .unwrap();
    drop(store);
    let connection = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    connection
        .execute_batch("ALTER TABLE rooms DROP COLUMN summary_json")
        .unwrap();
    drop(connection);
    for _ in 0..2 {
        let store = FlockStore::open(dir.path()).unwrap();
        assert_eq!(store.get_room(&room.id).unwrap().unwrap(), room);
    }
    let store = FlockStore::open(dir.path()).unwrap();
    assert!(
        store
            .publish_room_summary(&room.id, "chatgpt", "Migrated result", None, None)
            .is_ok()
    );
}

#[test]
fn concurrent_summary_writers_cannot_both_win() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let room = store
        .create_room(None, &["chatgpt".into()], None, None)
        .unwrap();
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|index| {
            let store = FlockStore::open(dir.path()).unwrap();
            let room = room.id.clone();
            let gate = gate.clone();
            std::thread::spawn(move || {
                gate.wait();
                store.publish_room_summary(&room, "chatgpt", &format!("result {index}"), None, None)
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(FlockError::InvalidRequest(_))))
            .count(),
        1
    );
}
