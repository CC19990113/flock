use flock_core::{
    ChannelParticipant, ChatMessage, FlockError, MAIN_CHANNEL_ID, RoomChannel, RoomChannelKey,
};
use flock_store::{
    FlockStore,
    RoomChannelRole::{Authority, Replica},
};
use rusqlite::{Connection, params};
use std::sync::Barrier;

fn participant(node: &str, peer: &str) -> ChannelParticipant {
    (node.to_owned(), peer.to_owned())
}

fn key(peers: &[&str]) -> RoomChannelKey {
    let members: Vec<_> = peers.iter().map(|p| participant("node", p)).collect();
    RoomChannelKey::new(&members).unwrap()
}

fn create(store: &FlockStore, room: &str, key: &RoomChannelKey, id: Option<&str>) -> RoomChannel {
    store
        .ensure_room_channel(room, key, "Subset", "pi", Authority, id)
        .unwrap()
}

fn message(room: &str, id: &str, at: i64) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: room.into(),
        from_peer: "pi".into(),
        from_session: None,
        content: id.into(),
        reply_to: None,
        hop_count: 0,
        attachments: vec![],
        created_at: at,
        token_usage: None,
    }
}

#[test]
fn canonical_order_and_duplicates_converge_without_relabeling() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let ab = key(&["a", "b"]);
    let ba = key(&["b", "a", "b"]);
    assert_eq!(ab, ba);
    assert_eq!(ab.as_json(), r#"[["node","a"],["node","b"]]"#);
    let first = create(&store, "r", &ab, None);
    let second = store
        .ensure_room_channel("r", &ba, "Other label", "b", Authority, None)
        .unwrap();
    assert_eq!(first, second);
    assert_ne!(first.channel_id, MAIN_CHANNEL_ID);
    assert_eq!(store.list_room_channels("r").unwrap().len(), 2);
}

#[test]
fn opaque_remote_nodes_sort_by_utf8_components_before_json_escaping() {
    let pairs = [
        participant("😀", "pi"),
        participant("n:2", "z"),
        participant("n:2:west", "a"),
        participant("\u{e000}", "pi"),
        participant("n:2", "a"),
        participant("n:2", "a"),
        participant("n", "z"),
        participant("n:\"east", "pi"),
    ];
    let encoded = RoomChannelKey::new(&pairs).unwrap();
    assert_eq!(
        encoded.as_json(),
        concat!(
            r#"[["n","z"],["n:\"east","pi"],["n:2","a"],["n:2","z"],"#,
            r#"["n:2:west","a"],"#,
            "[\"\u{e000}\",\"pi\"],[\"😀\",\"pi\"]]"
        )
    );
    let decoded: Vec<ChannelParticipant> = serde_json::from_str(encoded.as_json()).unwrap();
    assert_eq!(decoded[4], participant("n:2:west", "a"));
}

#[test]
fn human_is_opt_in_and_invalid_participants_never_become_main() {
    let members = [participant("node", "pi"), participant("remote:1", "human")];
    assert_eq!(RoomChannelKey::new(&members).unwrap(), key(&["pi"]));
    assert_eq!(
        RoomChannelKey::including_human(&members).unwrap().as_json(),
        r#"[["node","pi"],["remote:1","human"]]"#
    );
    assert!(RoomChannelKey::new(&members[1..]).is_err());
    assert!(RoomChannelKey::including_human(&members[1..]).is_ok());
    assert!(RoomChannelKey::new(&[]).is_err());
    assert!(RoomChannelKey::including_human(&[]).is_err());
    for (node, peer) in [
        ("", "pi"),
        (" ", "pi"),
        ("node\u{3000}", "pi"),
        ("bad\0node", "pi"),
        ("n", ""),
        ("n", "  "),
        ("n", "a b"),
        ("n", "\n"),
        ("n", "mac:pi"),
        ("n", "@pi"),
        ("n", "all"),
        ("n", "HUMAN"),
    ] {
        assert!(matches!(
            RoomChannelKey::new(&[participant(node, peer)]),
            Err(FlockError::InvalidRequest(_))
        ));
    }
}

#[test]
fn main_is_not_the_full_room_subset_even_when_empty() {
    let store = FlockStore::open_in_memory().unwrap();
    let members = ["a", "b", "c", "d"].map(String::from);
    let room = store.create_room(None, &members, None, None).unwrap();
    let id = &room.id;
    let full = key(&["a", "b", "c", "d"]);
    assert!(
        store
            .ensure_room_channel(id, &full, "All", "pi", Authority, Some(MAIN_CHANNEL_ID))
            .is_err()
    );
    let subset = create(&store, id, &full, None);
    let channels = store.list_room_channels(id).unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].channel.channel_id, "main");
    assert_eq!(channels[0].channel.canonical_key_json, "[]");
    assert_eq!(channels[1].channel, subset);
    assert!(
        channels
            .iter()
            .all(|c| c.message_count == 0 && c.last_at.is_none())
    );
    let main = message(id, "main-msg", 1);
    let all = message(id, "subset-msg", 2);
    store
        .insert_message_in_channel(&main, MAIN_CHANNEL_ID)
        .unwrap();
    store
        .insert_message_in_channel(&all, &subset.channel_id)
        .unwrap();
    assert_eq!(
        store
            .list_room_messages_in_channel(id, MAIN_CHANNEL_ID, 5)
            .unwrap(),
        std::slice::from_ref(&main)
    );
    assert_eq!(store.list_room_messages(id, 5).unwrap(), [main, all]);
    assert!(store.delete_room(id).unwrap());
    assert!(store.list_room_channels(id).unwrap().is_empty());
}

#[test]
fn channel_assignment_is_immutable_for_authority_and_replica() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let assigned = create(&store, "r", &key(&["a", "b"]), Some("ch-1"));
    let ba = key(&["b", "a"]);
    for role in [Authority, Replica] {
        let ensure = |subset: &RoomChannelKey, id| {
            store.ensure_room_channel("r", subset, "New label", "b", role, id)
        };
        assert_eq!(ensure(&ba, None).unwrap(), assigned);
        assert_eq!(ensure(&ba, Some("ch-1")).unwrap(), assigned);
        assert!(matches!(
            ensure(&ba, Some("ch-2")),
            Err(FlockError::InvalidRequest(_))
        ));
        assert!(matches!(
            ensure(&key(&["c"]), Some("ch-1")),
            Err(FlockError::InvalidRequest(_))
        ));
    }
    let channels = store.list_room_channels("r").unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[1].channel, assigned);
}

#[test]
fn missing_room_is_not_a_storage_failure_or_an_implicit_room_creation() {
    let store = FlockStore::open_in_memory().unwrap();
    let ab = key(&["a", "b"]);
    for role in [Authority, Replica] {
        let ensure = |room| store.ensure_room_channel(room, &ab, "AB", "pi", role, Some("ch-1"));
        assert!(matches!(ensure("  "), Err(FlockError::InvalidRequest(_))));
        assert!(matches!(ensure("missing"), Err(FlockError::NotFound(_))));
    }
    assert!(store.list_room_channels("missing").unwrap().is_empty());
}

#[test]
fn replica_requires_authority_assignment_and_valid_metadata() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let ab = key(&["a", "b"]);
    let replica = |id| store.ensure_room_channel("r", &ab, "AB", "pi", Replica, id);
    assert!(replica(None).is_err());
    for id in ["", " ", "MAIN", "main", "a:b", "a/b", "bad\0id"] {
        assert!(replica(Some(id)).is_err());
    }
    assert!(
        store
            .ensure_room_channel("r", &ab, " ", "pi", Authority, None)
            .is_err()
    );
    assert!(
        store
            .ensure_room_channel("r", &ab, "AB", "", Authority, None)
            .is_err()
    );
    assert_eq!(store.list_room_channels("r").unwrap().len(), 1);
    let assigned = replica(Some("c-42")).unwrap();
    assert_eq!(assigned.channel_id, "c-42");
    assert_eq!(store.list_room_channels("r").unwrap().len(), 2);
}

#[test]
fn independent_sqlite_connections_converge_under_concurrent_ab_ba_creation() {
    let dir = tempfile::tempdir().unwrap();
    let left = FlockStore::open(dir.path()).unwrap();
    left.ensure_room(Some("r"), None).unwrap();
    let right = FlockStore::attach_adapter(dir.path()).unwrap();
    let barrier = Barrier::new(2);
    let race = |store: &FlockStore, members: &[&str]| {
        let subset = key(members);
        barrier.wait();
        create(store, "r", &subset, None)
    };
    std::thread::scope(|scope| {
        let ab = scope.spawn(|| race(&left, &["a", "b"]));
        let ba = race(&right, &["b", "a"]);
        assert_eq!(ab.join().unwrap(), ba);
    });
    assert_eq!(left.list_room_channels("r").unwrap().len(), 2);
}

#[test]
fn both_unique_constraints_are_enforced_in_sql_and_scoped_to_room() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    for room in ["r", "other"] {
        store.ensure_room(Some(room), None).unwrap();
    }
    let ab = key(&["a", "b"]);
    let ac = key(&["a", "c"]);
    create(&store, "r", &ab, Some("c1"));
    assert!(
        store
            .insert_message_in_channel(&message("other", "bad", 1), "c1")
            .is_err()
    );
    assert!(store.get_message("bad").unwrap().is_none());
    create(&store, "other", &ab, Some("c1"));
    let conn = Connection::open(dir.path().join("flock.db")).unwrap();
    for (id, subset) in [("c1", ac), ("c2", ab)] {
        let err = conn.execute(
            "INSERT INTO room_channels (room_id,channel_id,canonical_key_json,display_label,created_by,created_at)
             VALUES ('r',?1,?2,'label','pi',1)",
            params![id, subset.as_json()],
        ).unwrap_err();
        assert_eq!(
            err.sqlite_error().unwrap().extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        );
    }
}

#[test]
fn empty_main_is_visible_and_subset_history_matches_room_order() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let empty = store.list_room_channels("r").unwrap();
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].channel.channel_id, MAIN_CHANNEL_ID);
    assert_eq!((empty[0].message_count, empty[0].last_at), (0, None));
    create(&store, "r", &key(&["a", "b"]), Some("ab"));
    let page = |channel, limit| {
        store
            .list_room_messages_in_channel("r", channel, limit)
            .unwrap()
    };
    assert!(page("ab", 5).is_empty());
    for (id, at) in [("newest", 9), ("first", 5), ("second", 5), ("oldest", 1)] {
        store
            .insert_message_in_channel(&message("r", id, at), "ab")
            .unwrap();
    }
    assert!(page(MAIN_CHANNEL_ID, 5).is_empty());
    assert_eq!(
        page("ab", 2),
        [message("r", "second", 5), message("r", "newest", 9)]
    );
    for limit in [0, 1, 2, 3, 4, usize::MAX] {
        assert_eq!(
            page("ab", limit),
            store.list_room_messages("r", limit).unwrap()
        );
    }
    let channels = store.list_room_channels("r").unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0], empty[0]);
    assert_eq!(
        (channels[1].message_count, channels[1].last_at),
        (4, Some(9))
    );
}

#[test]
fn channel_filter_precedes_limit_and_stats_ignore_other_rooms() {
    let store = FlockStore::open_in_memory().unwrap();
    for room in ["r", "other"] {
        store.ensure_room(Some(room), None).unwrap();
        create(&store, room, &key(&["a", "b"]), Some("ab"));
    }
    for name in ["oldest", "middle", "latest"] {
        store
            .insert_message_in_channel(&message("r", name, 5), "ab")
            .unwrap();
    }
    for at in 10..210 {
        store
            .insert_message(&message("r", &format!("busy-{at}"), at))
            .unwrap();
    }
    store
        .insert_message_in_channel(&message("other", "foreign", 999), "ab")
        .unwrap();
    assert!(
        store
            .list_room_messages_in_channel("r", "ab", 0)
            .unwrap()
            .is_empty()
    );
    let page = store.list_room_messages_in_channel("r", "ab", 2).unwrap();
    assert_eq!(page, [message("r", "middle", 5), message("r", "latest", 5)]);
    let channels = store.list_room_channels("r").unwrap();
    assert_eq!(channels.len(), 2);
    let main = &channels[0];
    let ab = &channels[1];
    assert_eq!((main.message_count, main.last_at), (200, Some(209)));
    assert_eq!((ab.message_count, ab.last_at), (3, Some(5)));
}

#[test]
fn legacy_database_migrates_before_index_creation_and_reopens_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flock.db");
    Connection::open(&path).unwrap().execute_batch(
        "CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL,
                            updated_at INTEGER NOT NULL);
         CREATE TABLE messages (
            id TEXT PRIMARY KEY, room_id TEXT NOT NULL, from_peer TEXT NOT NULL, from_session TEXT,
            content TEXT NOT NULL, reply_to TEXT, hop_count INTEGER NOT NULL DEFAULT 0,
            attachments_json TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL
         );
         INSERT INTO rooms VALUES ('r','Legacy',1,1);
         INSERT INTO messages (id,room_id,from_peer,content,created_at) VALUES ('before','r','pi','before',1);"
    ).unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let channels = store.list_room_channels("r").unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].channel.channel_id, MAIN_CHANNEL_ID);
    assert_eq!(
        (channels[0].message_count, channels[0].last_at),
        (1, Some(1))
    );
    create(&store, "r", &key(&["a", "b"]), Some("ab"));
    store
        .insert_message_in_channel(&message("r", "after", 2), "ab")
        .unwrap();
    drop(store);
    let reopened = FlockStore::open(dir.path()).unwrap();
    assert_eq!(
        reopened
            .list_room_messages_in_channel("r", MAIN_CHANNEL_ID, 10)
            .unwrap(),
        [message("r", "before", 1)]
    );
    assert_eq!(
        reopened
            .list_room_messages_in_channel("r", "ab", 10)
            .unwrap(),
        [message("r", "after", 2)]
    );
    let conn = Connection::open(&path).unwrap();
    let definition: (bool, String) = conn.query_row(
        "SELECT [notnull], dflt_value FROM pragma_table_info('messages') WHERE name='channel_id'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(definition, (true, "'main'".to_string()));
    let columns: String = conn.query_row(
        "SELECT group_concat(name, ',') FROM pragma_index_info('idx_messages_room_channel_created')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(columns, "room_id,channel_id,created_at");
}

#[test]
fn tool_post_requires_each_supplied_session_and_parent() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("r"), None).unwrap();
    let posted = |sid, parent, since| {
        store
            .peer_posted_in_channel_since("r", MAIN_CHANNEL_ID, "pi", sid, parent, since)
            .unwrap()
    };
    let mut row = message("r", "parent", 1);
    store.insert_message(&row).unwrap();
    assert!(posted(None, None, 1));
    assert!(!posted(Some("s"), None, 1));
    assert!(!posted(None, Some("parent"), 1));
    row.id = "other".into();
    row.from_session = Some("s".into());
    row.created_at = 2;
    store.insert_message(&row).unwrap();
    assert!(posted(Some("s"), None, 2));
    assert!(!posted(Some("s"), Some("parent"), 2));
    row.id = "unattributed".into();
    row.from_session = None;
    row.reply_to = Some("parent".into());
    row.created_at = 3;
    store.insert_message(&row).unwrap();
    assert!(posted(None, Some("parent"), 3));
    assert!(!posted(Some("s"), Some("parent"), 1));
    row.id = "answer".into();
    row.from_session = Some("s".into());
    row.created_at = 4;
    store.insert_message(&row).unwrap();
    assert!(posted(Some("s"), Some("parent"), 4));
    assert!(!posted(Some("s"), Some("parent"), 5));
    assert!(!posted(Some("another"), Some("parent"), 4));
    assert!(!posted(Some("s"), Some("other"), 4));
}
