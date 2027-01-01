use flock_core::{FlockError, Room, RoomSummary};
use flock_store::FlockStore;
use rusqlite::Connection;
use serde_json::json;
use std::sync::Barrier;

fn summary(content: &str) -> RoomSummary {
    RoomSummary {
        content: content.into(),
        conclusion: Some("Ready for review".into()),
        completed: vec!["Implementation".into()],
        open_issues: vec!["Review pending".into()],
        next_steps: vec!["Run tests".into()],
        updated_by: "dsh".into(),
        updated_at: 42,
        source_message_id: Some("message-1".into()),
        rev: 99, // Caller-provided revisions must not control the store's counter.
        idempotency_key: None,
    }
}

fn store_with_room() -> FlockStore {
    let store = FlockStore::open_in_memory().unwrap();
    let room = store.ensure_room(Some("r"), None).unwrap();
    assert_eq!(room.summary, None);
    assert_eq!(room.authority_hub_id, None);
    assert_eq!(room.authority_epoch, 0);
    store
}

fn store_with_db() -> (tempfile::TempDir, FlockStore, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let db = Connection::open(dir.path().join("flock.db")).unwrap();
    (dir, store, db)
}

fn assert_conflict(error: FlockError, field: &str) {
    assert!(
        matches!(&error, FlockError::Conflict(msg) if msg.contains("conflict") && msg.contains(field)),
        "expected a {field} conflict, got {error}"
    );
}

#[test]
fn bound_clear_checks_room_and_round_before_replaying_the_write() {
    let store = store_with_room();
    store
        .set_room_members("r", &["pi".into(), "dsh".into()])
        .unwrap();
    let round = store
        .claim_room_round("r", "root", "review", &[("a", "pi"), ("b", "dsh")], "pi")
        .unwrap()
        .round;
    let clear = |author: &str, room_epoch, round_epoch| {
        store.write_room_summary_guarded(
            "r",
            author,
            None,
            Some(0),
            Some("clear".into()),
            flock_store::SummaryGuards {
                expected_authority_epoch: Some(room_epoch),
                local_node_id: Some("a"),
                round: Some((&round.round_id, round_epoch)),
            },
        )
    };
    assert!(matches!(
        clear("dsh", 0, 1),
        Err(FlockError::PermissionDenied(_))
    ));
    assert!(matches!(clear("pi", 1, 1), Err(FlockError::Conflict(_))));
    assert!(matches!(clear("pi", 0, 0), Err(FlockError::Conflict(_))));
    assert!(matches!(
        store.clear_room_summary("r", Some(0), Some(1)),
        Err(FlockError::Conflict(_))
    ));
    assert!(clear("pi", 0, 1).unwrap().1);
    assert!(!clear("pi", 0, 1).unwrap().1);
    store
        .close_round("r", &round.round_id, "pi", Some(1))
        .unwrap();
    assert!(matches!(clear("pi", 0, 1), Err(FlockError::Conflict(_))));
    let room = store.get_room("r").unwrap().unwrap();
    assert_eq!((room.summary_rev, room.authority_epoch), (1, 0));
    store.set_room_authority("r", Some("b"), true).unwrap();
    assert!(matches!(
        clear("human", 1, 1),
        Err(FlockError::PermissionDenied(_))
    ));
}

#[test]
fn summary_revisions_advance_on_set_update_and_clear() {
    let store = store_with_room();
    let first = store
        .set_room_summary("r", summary("first"), Some(0), Some(0))
        .unwrap();
    assert_eq!(
        first.summary,
        Some(RoomSummary {
            rev: 1,
            ..summary("first")
        })
    );
    assert_eq!(store.get_room("r").unwrap().unwrap(), first);

    let second = store
        .set_room_summary("r", summary("second"), Some(1), None)
        .unwrap();
    assert_eq!(second.summary.as_ref().unwrap().rev, 2);
    assert_conflict(
        store
            .set_room_summary("r", summary("stale"), Some(1), None)
            .unwrap_err(),
        "summary_rev",
    );
    assert_conflict(
        store.clear_room_summary("r", Some(1), None).unwrap_err(),
        "summary_rev",
    );
    assert_eq!(store.get_room("r").unwrap().unwrap(), second);

    let empty = store.clear_room_summary("r", Some(2), None).unwrap();
    assert_eq!(empty.summary, None);
    assert_eq!(store.get_room("r").unwrap().unwrap(), empty);
    for stale in [0, 2] {
        assert_conflict(
            store
                .set_room_summary("r", summary("stale"), Some(stale), None)
                .unwrap_err(),
            "summary_rev",
        );
    }
    store.clear_room_summary("r", Some(3), None).unwrap();
    let restored = store
        .set_room_summary("r", summary("new"), Some(4), None)
        .unwrap();
    assert_eq!(restored.summary.unwrap().rev, 5);
}

#[test]
fn retries_bypass_stale_base_but_not_the_authority_fence() {
    let store = store_with_room();
    let mut request = summary("original");
    request.idempotency_key = Some("edit-1".into());
    let first = store
        .set_room_summary("r", request.clone(), Some(0), Some(0))
        .unwrap();
    request.content = "retry".into();
    let retry = store
        .set_room_summary("r", request.clone(), Some(0), Some(0))
        .unwrap();
    assert_eq!(retry, first);
    assert_eq!(store.get_room("r").unwrap().unwrap(), first);

    let fenced = store.set_room_authority("r", Some("hub"), true).unwrap();
    assert_eq!(fenced.summary, first.summary);
    for wrong_epoch in [0, 2] {
        assert_conflict(
            store
                .set_room_summary("r", request.clone(), Some(0), Some(wrong_epoch))
                .unwrap_err(),
            "authority_epoch",
        );
    }
    assert_eq!(store.get_room("r").unwrap().unwrap(), fenced);
    request.idempotency_key = Some("edit-2".into());
    assert_conflict(
        store
            .set_room_summary("r", request.clone(), Some(1), Some(0))
            .unwrap_err(),
        "authority_epoch",
    );
    let next = store
        .set_room_summary("r", request, Some(1), Some(1))
        .unwrap();
    assert_eq!(next.summary.unwrap().rev, 2);
    assert_eq!(next.authority_epoch, 1);
    assert_eq!(next.authority_hub_id.as_deref(), Some("hub"));
}

#[test]
fn blank_keys_are_absent_and_clears_forget_the_previous_key() {
    let store = store_with_room();
    let mut request = summary("progress");
    for (rev, key) in [(1, ""), (2, ""), (3, "  "), (4, "  "), (5, "\t\n")] {
        request.idempotency_key = Some(key.into());
        let room = store
            .set_room_summary("r", request.clone(), None, None)
            .unwrap();
        let saved = room.summary.unwrap();
        assert_eq!(saved.rev, rev);
        assert_eq!(saved.idempotency_key, None);
    }
    request.idempotency_key = Some("edit-3".into());
    store
        .set_room_summary("r", request.clone(), None, None)
        .unwrap();
    store.clear_room_summary("r", None, None).unwrap();
    let room = store.set_room_summary("r", request, None, None).unwrap();
    assert_eq!(room.summary.unwrap().rev, 8);
}

#[test]
fn authority_is_normalized_and_room_updates_preserve_summary_state() {
    let store = FlockStore::open_in_memory().unwrap();
    let created = store
        .create_room(None, &["dsh".into()], None, None)
        .unwrap();
    let id = &created.id;
    assert_eq!(created, store.get_room(id).unwrap().unwrap());
    let assigned = store
        .set_room_authority(id, Some("  hub-a  "), false)
        .unwrap();
    assert_eq!(assigned.authority_hub_id.as_deref(), Some("hub-a"));
    assert_eq!(assigned.authority_epoch, 0);
    let bumped = store.set_room_authority(id, Some("hub-a"), true).unwrap();
    assert_eq!(bumped.authority_epoch, 1);
    let saved = store
        .set_room_summary(id, summary("status"), Some(0), Some(1))
        .unwrap();
    let renamed = store
        .update_room(id, Some("renamed"), None)
        .unwrap()
        .unwrap();
    assert_eq!(renamed.summary, saved.summary);
    assert_eq!(renamed.authority_epoch, 1);
    assert_eq!(renamed.authority_hub_id.as_deref(), Some("hub-a"));
    assert_eq!(store.ensure_room(Some(id), None).unwrap(), renamed);
    assert_eq!(store.list_rooms().unwrap(), vec![renamed]);

    let cleared = store.clear_room_summary(id, Some(1), None).unwrap();
    assert_eq!(cleared.authority_hub_id.as_deref(), Some("hub-a"));
    assert_eq!(cleared.authority_epoch, 1);
    let blank = store.set_room_authority(id, Some(" \t"), false).unwrap();
    assert_eq!(blank.authority_hub_id, None);
    assert_eq!(blank.authority_epoch, 1);
    store.set_room_authority(id, Some("hub-b"), true).unwrap();
    let unassigned = store.set_room_authority(id, None, true).unwrap();
    assert_eq!(unassigned.authority_hub_id, None);
    assert_eq!(unassigned.authority_epoch, 3);
    assert_eq!(store.get_room(id).unwrap().unwrap(), unassigned);
}

#[test]
fn missing_rooms_return_not_found_before_any_preconditions() {
    let store = FlockStore::open_in_memory().unwrap();
    for result in [
        store.set_room_summary("missing", summary("first"), Some(1), Some(1)),
        store.clear_room_summary("missing", Some(1), None),
        store.set_room_authority("missing", None, true),
    ] {
        assert!(matches!(result, Err(FlockError::NotFound(_))));
    }
    assert!(store.list_rooms().unwrap().is_empty());
}

#[test]
fn legacy_rooms_migrate_idempotently_and_keep_the_revision_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("flock.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE rooms (
                id TEXT PRIMARY KEY, title TEXT NOT NULL,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );
            INSERT INTO rooms VALUES ('r', 'Legacy', 1, 2);",
        )
        .unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let legacy = store.get_room("r").unwrap().unwrap();
    assert_eq!(legacy.title, "Legacy");
    assert_eq!(legacy.updated_at, 2);
    assert_eq!(legacy.summary, None);
    assert_eq!(legacy.authority_hub_id, None);
    assert_eq!(legacy.authority_epoch, 0);
    let saved = store
        .set_room_summary("r", summary("persisted"), Some(0), Some(0))
        .unwrap();
    assert!(saved.updated_at > legacy.updated_at);
    let assigned = store.set_room_authority("r", Some("hub"), true).unwrap();
    drop(store);

    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(reopened.get_room("r").unwrap().unwrap(), assigned);
    reopened.clear_room_summary("r", Some(1), None).unwrap();
    drop(reopened);
    let state: (Option<String>, u64) = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT summary_json, summary_rev FROM rooms WHERE id = 'r'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, (None, 2));
    let store = FlockStore::open(dir.path()).unwrap();
    let next = store
        .set_room_summary("r", summary("after clear"), Some(2), Some(1))
        .unwrap();
    assert_eq!(next.summary.unwrap().rev, 3);
}

#[test]
fn legacy_room_and_minimal_summary_json_have_compatible_defaults() {
    let room: Room = serde_json::from_value(json!({
        "id": "r", "title": "Legacy", "created_at": 1, "updated_at": 2
    }))
    .unwrap();
    assert_eq!(room.summary, None);
    assert_eq!(room.authority_hub_id, None);
    assert_eq!(room.authority_epoch, 0);
    let encoded = serde_json::to_value(room).unwrap();
    assert!(encoded.get("summary").is_none());
    assert_eq!(
        encoded.get("authority_hub_id"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(encoded["summary_rev"], 0);
    assert_eq!(encoded["authority_epoch"], 0);

    let minimal: RoomSummary = serde_json::from_value(json!({
        "content": "status", "updated_by": "dsh", "updated_at": 2, "rev": 1
    }))
    .unwrap();
    assert_eq!(minimal.conclusion, None);
    assert_eq!(minimal.source_message_id, None);
    assert_eq!(minimal.idempotency_key, None);
    let encoded = serde_json::to_value(minimal).unwrap();
    for field in ["completed", "open_issues", "next_steps"] {
        assert_eq!(encoded[field], json!([]));
    }
    for field in ["conclusion", "source_message_id", "idempotency_key"] {
        assert!(encoded.get(field).is_none());
    }
}

#[test]
fn negative_sqlite_counters_are_rejected_instead_of_wrapping() {
    let (_dir, store, db) = store_with_db();
    db.execute("UPDATE rooms SET summary_rev = -1 WHERE id = 'r'", [])
        .unwrap();
    assert!(matches!(
        store.set_room_summary("r", summary("status"), Some(0), None),
        Err(FlockError::Storage(_))
    ));
    db.execute(
        "UPDATE rooms SET summary_rev = 0, authority_epoch = -1 WHERE id = 'r'",
        [],
    )
    .unwrap();
    assert!(matches!(store.get_room("r"), Err(FlockError::Storage(_))));
    assert!(matches!(
        store.set_room_authority("r", Some("hub"), false),
        Err(FlockError::Storage(_))
    ));
}

#[test]
fn corrupt_summary_is_reported_not_silently_replaced() {
    let (_dir, store, db) = store_with_db();
    db.execute("UPDATE rooms SET summary_json = '{' WHERE id = 'r'", [])
        .unwrap();
    for error in [
        store.get_room("r").unwrap_err(),
        store.list_rooms().unwrap_err(),
        store
            .set_room_summary("r", summary("replacement"), None, None)
            .unwrap_err(),
        store.clear_room_summary("r", None, None).unwrap_err(),
    ] {
        assert!(
            matches!(&error, FlockError::Storage(msg) if msg.contains("invalid summary_json for room 'r'")),
            "unexpected error: {error}"
        );
    }
    let json: String = db
        .query_row("SELECT summary_json FROM rooms WHERE id = 'r'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(json, "{");
}

#[test]
fn exhausted_sqlite_counters_do_not_wrap_or_partially_change_the_room() {
    let (_dir, store, db) = store_with_db();
    db.execute(
        "UPDATE rooms SET summary_rev = ?1, authority_epoch = ?1, updated_at = 1 WHERE id = 'r'",
        [i64::MAX],
    )
    .unwrap();
    let before = store.get_room("r").unwrap().unwrap();
    for result in [
        store.set_room_summary("r", summary("overflow"), None, None),
        store.clear_room_summary("r", None, None),
        store.set_room_authority("r", Some("hub"), true),
    ] {
        assert!(matches!(result, Err(FlockError::Storage(_))));
    }
    assert_eq!(store.get_room("r").unwrap().unwrap(), before);
    let rev: i64 = db
        .query_row("SELECT summary_rev FROM rooms WHERE id = 'r'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rev, i64::MAX);
}

#[test]
fn concurrent_connections_cannot_both_commit_the_same_base_revision() {
    let dir = tempfile::tempdir().unwrap();
    let a = FlockStore::open(dir.path()).unwrap();
    a.ensure_room(Some("r"), None).unwrap();
    let b = FlockStore::open(dir.path()).unwrap();
    let start = Barrier::new(2);
    let write = |store: &FlockStore, content: &str| {
        start.wait();
        store.set_room_summary("r", summary(content), Some(0), Some(0))
    };
    let (one, two) = std::thread::scope(|scope| {
        let other = scope.spawn(|| write(&b, "second"));
        (write(&a, "first"), other.join().unwrap())
    });
    let (winner, conflict) = match (one, two) {
        (Ok(room), Err(error)) | (Err(error), Ok(room)) => (room, error),
        results => panic!("expected one successful commit, got {results:?}"),
    };
    assert_conflict(conflict, "summary_rev");
    assert_eq!(winner.summary.as_ref().unwrap().rev, 1);
    assert_eq!(a.get_room("r").unwrap().unwrap(), winner);
    assert_eq!(b.get_room("r").unwrap().unwrap(), winner);
}
