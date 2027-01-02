//! Cross-PR invariants. The second store opens the same sqlite file through
//! a different connection so the tests also cover the database writer lock.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, MAIN_CHANNEL_ID, RoomChannelKey, SessionStrategy,
};
use flock_store::{
    AWAITING_DISPATCH_START, FlockStore, GLOBAL_PAUSED_REASON, LOCAL_PULL_PENDING,
    LOCAL_PULL_TAKEN, ROOM_PAUSED_REASON,
};
use rusqlite::{Connection, params};
use std::sync::Barrier;

fn message(id: &str) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: "R".into(),
        from_peer: "human".into(),
        from_session: None,
        content: format!("needle {id} 来源"),
        reply_to: None,
        hop_count: 0,
        attachments: vec![],
        created_at: 1000,
        token_usage: None,
    }
}

fn delivery(msg: &ChatMessage, peer: &str, pull: bool) -> DeliveryRecord {
    DeliveryRecord {
        id: format!("{}-{peer}", msg.id),
        message_id: msg.id.clone(),
        room_id: msg.room_id.clone(),
        from_peer: msg.from_peer.clone(),
        target_peer: peer.into(),
        target_session: Some("C2".into()),
        session_strategy: SessionStrategy::Existing {
            session_id: "C2".into(),
            fallback_to_new: false,
        },
        status: DeliveryStatus::Queued,
        attempts: 0,
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        created_at: msg.created_at,
        updated_at: msg.created_at,
        delivered_at: None,
        lease_until: None,
        wait_reason: pull.then(|| LOCAL_PULL_PENDING.into()),
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
    }
}

fn post(store: &FlockStore, id: &str, pull: bool) -> DeliveryRecord {
    let msg = message(id);
    let (_, _, mut rows, _) = store
        .publish_message_with_deliveries_idempotent(
            &msg,
            Some(MAIN_CHANNEL_ID),
            None,
            "",
            "N",
            &[delivery(&msg, "codex", pull)],
            None,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    rows.pop().unwrap()
}

fn reserve(store: &FlockStore, row: &DeliveryRecord) -> Option<DeliveryRecord> {
    let next = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        wait_reason: Some(AWAITING_DISPATCH_START.into()),
        ..row.clone()
    };
    store.update_delivery_if_current(row, &next, true).unwrap()
}

fn take(store: &FlockStore, row: &DeliveryRecord) -> Option<DeliveryRecord> {
    let next = DeliveryRecord {
        status: DeliveryStatus::Dispatched,
        attempts: row.attempts + 1,
        wait_reason: Some(LOCAL_PULL_TAKEN.into()),
        ..row.clone()
    };
    store.update_delivery_if_current(row, &next, true).unwrap()
}

fn subset(a: &str, b: &str) -> RoomChannelKey {
    RoomChannelKey::new(&[("N".into(), a.into()), ("N".into(), b.into())]).unwrap()
}

#[test]
fn channel_creation_message_request_operation_and_all_targets_commit_together() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let db = Connection::open(dir.path().join("flock.db")).unwrap();
    let msg = message("m");
    let a = delivery(&msg, "a", false);
    let b = delivery(&msg, "b", false);
    let rows = [a, b];
    let op = Some(("human", "op", "body"));
    let key = subset("a", "b");
    let publish = |n: usize| {
        store.publish_message_with_deliveries_idempotent(
            &msg,
            None,
            Some(&key),
            "a/b",
            "N",
            &rows[..n],
            op,
        )
    };
    for n in [2, 1] {
        let trigger = format!(
            "CREATE TRIGGER fail_target BEFORE INSERT ON deliveries WHEN NEW.target_peer='{}'
             BEGIN SELECT RAISE(ABORT, 'injected target write failure'); END;",
            rows[n - 1].target_peer
        );
        db.execute_batch(&trigger).unwrap();
        let err = publish(n).unwrap_err();
        assert!(
            err.to_string().contains("injected target write failure"),
            "{err}"
        );
        assert_eq!(store.list_room_channels("R").unwrap().len(), 1);
        assert!(store.get_message("m").unwrap().is_none());
        assert!(store.get_message_op("human", "op").unwrap().is_none());
        assert!(store.room_request("R", "m").unwrap().is_none());
        assert!(store.list_deliveries_for_message("m").unwrap().is_empty());
        db.execute_batch("DROP TRIGGER fail_target").unwrap();
    }
    // A failure after all delivery rows and the op metadata still rolls back.
    db.execute_batch(
        "CREATE TRIGGER fail_request BEFORE INSERT ON room_message_requests
         BEGIN SELECT RAISE(ABORT,'injected request failure'); END;",
    )
    .unwrap();
    assert!(
        publish(2)
            .unwrap_err()
            .to_string()
            .contains("injected request failure")
    );
    assert!(store.get_message_op("human", "op").unwrap().is_none());
    assert_eq!(store.list_room_channels("R").unwrap().len(), 1);
    db.execute_batch("DROP TRIGGER fail_request").unwrap();
    let (created, saved, deliveries, channel) = publish(2).unwrap();
    assert!(created);
    assert_eq!(saved, msg);
    assert_eq!(deliveries, rows);
    assert_eq!(
        store.room_request("R", "m").unwrap().unwrap().request_id,
        "m"
    );
    assert_eq!(
        store
            .room_channel_by_key("R", &subset("b", "a"))
            .unwrap()
            .unwrap()
            .channel_id,
        channel
    );
    let cancelled = store.cancel_delivery("m-a").unwrap().unwrap();
    let (created, saved, deliveries, same_channel) = publish(2).unwrap();
    assert!(!created);
    assert_eq!(saved, msg);
    assert_eq!(deliveries, [cancelled, rows[1].clone()]);
    assert_eq!(same_channel, channel);
    assert!(
        store
            .publish_message_with_deliveries_idempotent(
                &msg,
                None,
                Some(&key),
                "a/b",
                "N",
                &rows,
                Some(("human", "op", "other"))
            )
            .is_err()
    );
    assert!(
        store
            .publish_message_with_deliveries_idempotent(
                &msg,
                None,
                Some(&subset("a", "c")),
                "a/c",
                "N",
                &rows,
                op
            )
            .is_err()
    );
    assert_eq!(store.list_room_channels("R").unwrap().len(), 2);
}

#[test]
fn concurrent_first_send_ab_ba_and_same_operation_publish_one_request() {
    let dir = tempfile::tempdir().unwrap();
    let first = FlockStore::open(dir.path()).unwrap();
    first.ensure_room(Some("R"), None).unwrap();
    let second = FlockStore::open(dir.path()).unwrap();
    let gate = Barrier::new(2);
    let run = |store: &FlockStore, id: &str, key: RoomChannelKey| {
        let msg = message(id);
        gate.wait();
        store
            .publish_message_with_deliveries_idempotent(
                &msg,
                None,
                Some(&key),
                "a/b",
                "N",
                &[delivery(&msg, "a", false)],
                Some(("human", "op", "same")),
            )
            .unwrap()
    };
    let (one, two) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&first, "one", subset("a", "b")));
        let b = s.spawn(|| run(&second, "two", subset("b", "a")));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_ne!(one.0, two.0);
    assert_eq!(one.1, two.1);
    assert_eq!(one.2, two.2);
    assert_eq!(one.3, two.3);
    assert_eq!(first.list_room_messages("R", 20).unwrap().len(), 1);
    assert_eq!(first.list_room_channels("R").unwrap().len(), 2);
}

#[test]
fn unread_pull_survives_201_offers_and_two_restarts_without_reclaiming_taken() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let sent: Vec<_> = (0..201)
        .map(|i| post(&store, &format!("m{i}"), true))
        .collect();
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    assert_eq!(store.recover_deliveries_on_boot().unwrap(), sent);
    let pending = store.pending_local_pull("codex").unwrap();
    assert_eq!(pending, sent);
    for row in pending {
        assert_eq!(row.status, DeliveryStatus::Queued);
        assert_eq!(row.attempts, 0);
        assert!(row.delivered_at.is_none());
        assert!(reserve(&store, &row).is_none());
        let taken = take(&store, &row).unwrap();
        assert_eq!(taken.status, DeliveryStatus::Dispatched);
        assert_eq!(taken.attempts, 1);
        assert!(take(&store, &row).is_none());
    }
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    assert!(store.recover_deliveries_on_boot().unwrap().is_empty());
    assert!(store.pending_local_pull("codex").unwrap().is_empty());
    for row in sent {
        let taken = store.get_delivery(&row.id).unwrap().unwrap();
        assert_eq!(taken.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
        assert_eq!(taken.attempts, 1);
        assert_eq!(taken.target_session.as_deref(), Some("C2"));
    }
}

#[test]
fn either_pause_order_retains_pull_route_and_blocks_claim_until_last_resume() {
    for room_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        store.ensure_room(Some("R"), None).unwrap();
        let stale = post(&store, "before", true);
        let toggle = |s: &FlockStore, room: bool, paused: bool| {
            if room {
                s.set_room_paused("R", paused).unwrap();
            } else {
                s.set_paused(paused).unwrap();
            }
        };
        toggle(&store, room_first, true);
        let during = post(&store, "during", true);
        assert_eq!(during.status, DeliveryStatus::WaitingIdle);
        assert_eq!(
            during.wait_reason.as_deref(),
            Some(if room_first {
                ROOM_PAUSED_REASON
            } else {
                GLOBAL_PAUSED_REASON
            })
        );
        assert!(take(&store, &stale).is_none());
        assert!(take(&store, &during).is_none());
        toggle(&store, !room_first, true);
        let both = post(&store, "both", true);
        assert_eq!(both.status, DeliveryStatus::WaitingIdle);
        drop(store);
        let store = FlockStore::open(dir.path()).unwrap();
        store.recover_deliveries_on_boot().unwrap();
        assert!(store.pending_local_pull("codex").unwrap().is_empty());
        toggle(&store, room_first, false);
        assert!(store.pending_local_pull("codex").unwrap().is_empty());
        for row in [&stale, &during, &both] {
            let current = store.get_delivery(&row.id).unwrap().unwrap();
            assert_eq!(current.status, DeliveryStatus::WaitingIdle);
            assert!(take(&store, &current).is_none());
        }
        toggle(&store, !room_first, false);
        let ready = store.pending_local_pull("codex").unwrap();
        assert_eq!(ready.len(), 3);
        assert!(take(&store, &stale).is_none());
        for row in ready {
            assert_eq!(row.wait_reason.as_deref(), Some(LOCAL_PULL_PENDING));
            assert!(reserve(&store, &row).is_none());
            assert!(take(&store, &row).is_some());
            assert!(take(&store, &row).is_none());
        }
    }
}

#[test]
fn stale_pause_cancel_reserve_start_and_completion_never_revive_a_cancelled_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let other = FlockStore::open(dir.path()).unwrap();
    let a = post(&store, "a", false);
    let b = post(&store, "b", false);
    let c = post(&store, "c", false);
    let d = post(&store, "d", false);
    let e = post(&store, "e", false);
    let cancelled = other.cancel_delivery(&a.id).unwrap().unwrap();
    assert_eq!(cancelled.status, DeliveryStatus::Cancelled);
    assert!(reserve(&store, &a).is_none());
    assert_eq!(store.retry_delivery(&a.id).unwrap().unwrap(), cancelled);
    assert!(
        store
            .update_delivery(
                &a.id,
                DeliveryStatus::WaitingIdle,
                None,
                None,
                None,
                None,
                None
            )
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .schedule_delivery_retry(&a.id, 1, "late", 10)
            .unwrap()
            .is_none()
    );
    let rb = reserve(&store, &b).unwrap();
    let rc = reserve(&store, &c).unwrap();
    let rd = reserve(&store, &d).unwrap();
    let re = reserve(&store, &e).unwrap();
    other.cancel_delivery(&rb.id).unwrap();
    assert!(
        store
            .start_reserved_deliveries(&[rc.clone(), rb.clone()])
            .unwrap()
            .is_none()
    );
    assert_eq!(store.get_delivery(&rc.id).unwrap().unwrap(), rc);
    let started = store
        .start_reserved_deliveries(std::slice::from_ref(&rd))
        .unwrap()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(started.attempts, 1);
    assert_eq!(other.cancel_delivery(&d.id).unwrap().unwrap(), started);
    other.set_room_paused("R", true).unwrap();
    assert!(
        store
            .start_reserved_deliveries(std::slice::from_ref(&re))
            .unwrap()
            .is_none()
    );
    let done = DeliveryRecord {
        status: DeliveryStatus::Delivered,
        delivered_at: Some(123),
        ..started.clone()
    };
    assert!(
        store
            .update_delivery_if_current(&started, &done, false)
            .unwrap()
            .is_some()
    );
    other.cancel_delivery(&rc.id).unwrap();
    other.set_room_paused("R", false).unwrap();
    assert!(store.start_reserved_deliveries(&[re]).unwrap().is_none());
    for old in [a, b, c] {
        assert_eq!(
            store.get_delivery(&old.id).unwrap().unwrap().status,
            DeliveryStatus::Cancelled
        );
    }
    assert_eq!(
        store.get_delivery(&d.id).unwrap().unwrap().status,
        DeliveryStatus::Delivered
    );
    let next = store.get_delivery(&e.id).unwrap().unwrap();
    assert_eq!(next.status, DeliveryStatus::Queued);
    let r = reserve(&store, &next).unwrap();
    assert_eq!(
        store
            .start_reserved_deliveries(&[r])
            .unwrap()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn restart_requeues_only_never_started_reservations_and_preserves_unknown_effects() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let unstarted = reserve(&store, &post(&store, "first", false)).unwrap();
    let second = reserve(&store, &post(&store, "second", false)).unwrap();
    let started = store
        .start_reserved_deliveries(&[second])
        .unwrap()
        .unwrap()
        .pop()
        .unwrap();
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    for _ in 0..2 {
        let recovered = store.recover_deliveries_on_boot().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, unstarted.id);
        assert_eq!(recovered[0].status, DeliveryStatus::Queued);
        assert_eq!(recovered[0].attempts, 0);
        assert!(recovered[0].wait_reason.is_none());
        assert!(
            store
                .start_reserved_deliveries(std::slice::from_ref(&unstarted))
                .unwrap()
                .is_none()
        );
        let unknown = store.get_delivery(&started.id).unwrap().unwrap();
        assert_eq!(unknown.status, DeliveryStatus::Dispatched);
        assert_eq!(unknown.attempts, 1);
    }
    let current = store.get_delivery(&started.id).unwrap().unwrap();
    let receipt = DeliveryRecord {
        status: DeliveryStatus::Delivered,
        delivered_at: Some(4000),
        wait_reason: None,
        ..current.clone()
    };
    assert!(
        store
            .update_delivery_if_current(&current, &receipt, false)
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .update_delivery_if_current(&current, &receipt, false)
            .unwrap()
            .is_none()
    );
}

#[test]
fn cloud_claim_requires_unpaused_main_route_and_ack_requires_live_lease() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    store
        .set_room_cloud_opt_in_peers("R", &["codex".into()])
        .unwrap();
    let local = post(&store, "local", true);
    let cloud = post(&store, "cloud", false);
    let side = message("side");
    store
        .publish_message_with_deliveries(
            &side,
            None,
            Some(&subset("codex", "pi")),
            "side",
            "N",
            &[delivery(&side, "codex", false)],
        )
        .unwrap();
    let claim = || {
        store
            .claim_cloud_inbox_deliveries("codex", 100, 30, 1000)
            .unwrap()
    };
    assert!(
        store
            .ack_cloud_deliveries("codex", std::slice::from_ref(&cloud.id), 999)
            .is_err()
    );
    store.set_paused(true).unwrap();
    assert!(claim().is_empty());
    store.set_room_paused("R", true).unwrap();
    store.set_paused(false).unwrap();
    assert!(claim().is_empty());
    store.set_room_paused("R", false).unwrap();
    let rows = claim();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.id, cloud.id);
    store.set_paused(true).unwrap();
    assert!(
        store
            .ack_cloud_deliveries("codex", std::slice::from_ref(&local.id), 1010)
            .is_err()
    );
    assert!(
        store
            .ack_cloud_deliveries("codex", std::slice::from_ref(&cloud.id), 1030)
            .is_err()
    );
    let ack = store
        .ack_cloud_deliveries("codex", std::slice::from_ref(&cloud.id), 1029)
        .unwrap();
    assert_eq!(ack.acked_ids, [cloud.id]);
}

#[test]
fn channel_scope_precedes_paging_lookup_search_and_delivery_projection() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    store.ensure_room(Some("S"), None).unwrap();
    let first = message("source");
    let d = delivery(&first, "codex", false);
    let channel = store
        .publish_message_with_deliveries(
            &first,
            None,
            Some(&subset("codex", "pi")),
            "side",
            "N",
            std::slice::from_ref(&d),
        )
        .unwrap();
    for i in 0..1002 {
        post(&store, &format!("main{i}"), false);
    }
    let id = Some(channel.as_str());
    let (old, more) = store
        .list_room_channel_history_page("R", id, None, None, 1)
        .unwrap();
    assert!(!more);
    assert_eq!(old[0].message, first);
    assert_eq!(
        store.get_channel_message("R", "source").unwrap().unwrap(),
        old[0]
    );
    assert!(store.get_channel_message("S", "source").unwrap().is_none());
    for query in ["needle", "来源"] {
        let hits = store
            .search_messages_in_channel(query, Some("R"), id, 1)
            .unwrap();
        assert_eq!(hits[0].message, first);
    }
    assert_eq!(
        store
            .list_deliveries_for_messages("R", &["source"])
            .unwrap(),
        [d]
    );
    assert!(
        store
            .list_deliveries_for_messages("S", &["source"])
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list_room_channel_history_page("R", id, Some("main400"), None, 1)
            .is_err()
    );
    assert!(
        store
            .list_room_channel_history_page("R", id, Some("source"), Some("source"), 1)
            .is_err()
    );
    let mut expected = vec![first];
    for i in 0..22 {
        let msg = message(&format!("side{i}"));
        store.insert_message_in_channel(&msg, &channel).unwrap();
        expected.push(msg);
        store
            .insert_message(&message(&format!("noise{i}")))
            .unwrap();
    }
    let mut forward: Vec<ChatMessage> = vec![];
    loop {
        let anchor = forward.last().map(|m| m.id.as_str());
        let (rows, more) = store
            .list_room_channel_messages_after("R", id, anchor, 4)
            .unwrap();
        assert!(rows.iter().all(|item| item.channel_id == channel));
        forward.extend(rows.into_iter().map(|row| row.message));
        if !more {
            break;
        }
        assert!(forward.len() < expected.len());
    }
    assert_eq!(forward, expected);
    let mut backwards: Vec<ChatMessage> = vec![];
    loop {
        let anchor = backwards.first().map(|m| m.id.as_str());
        let (rows, more) = store
            .list_room_channel_history_page("R", id, None, anchor, 5)
            .unwrap();
        backwards.splice(..0, rows.into_iter().map(|row| row.message));
        if !more {
            break;
        }
        assert!(backwards.len() < expected.len());
    }
    assert_eq!(backwards, expected);
    let (tail, more) = store
        .list_room_channel_history_page("R", id, Some("side19"), None, 5)
        .unwrap();
    assert_eq!(tail.len(), 2);
    assert!(!more);
}

#[test]
fn pr71_and_pr72_databases_upgrade_twice_without_replaying_or_resetting_history() {
    for has_channels in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = Connection::open(dir.path().join("flock.db")).unwrap();
            db.execute_batch(
                "CREATE TABLE rooms(id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO rooms VALUES ('R','legacy',10,10);
                 CREATE TABLE messages(id TEXT PRIMARY KEY,room_id TEXT NOT NULL,from_peer TEXT NOT NULL,from_session TEXT,content TEXT NOT NULL,
                     reply_to TEXT,hop_count INTEGER NOT NULL DEFAULT 0,attachments_json TEXT NOT NULL DEFAULT '[]',created_at INTEGER NOT NULL);
                 INSERT INTO messages(id,room_id,from_peer,content,created_at) VALUES ('old','R','human','@codex',10);
                 CREATE TABLE deliveries(id TEXT PRIMARY KEY,message_id TEXT NOT NULL,room_id TEXT NOT NULL,from_peer TEXT NOT NULL,
                     target_peer TEXT NOT NULL,target_session TEXT,session_strategy_json TEXT NOT NULL,status TEXT NOT NULL,
                     attempts INTEGER NOT NULL DEFAULT 0,last_error TEXT,debounce_until INTEGER,created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,delivered_at INTEGER,wait_reason TEXT);",
            ).unwrap();
            if has_channels {
                db.execute_batch(
                    "ALTER TABLE rooms ADD COLUMN summary_rev INTEGER NOT NULL DEFAULT 0;
                     UPDATE rooms SET summary_rev=12;
                     ALTER TABLE messages ADD COLUMN channel_id TEXT NOT NULL DEFAULT 'main';
                     UPDATE messages SET channel_id='ch-012345abcdef';
                     CREATE TABLE room_channels(room_id TEXT NOT NULL,channel_id TEXT NOT NULL,canonical_key_json TEXT NOT NULL,
                         display_label TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL,
                         UNIQUE(room_id,channel_id), UNIQUE(room_id,canonical_key_json));"
                ).unwrap();
                db.execute("INSERT INTO room_channels VALUES ('R','ch-012345abcdef',?1,'subset','codex',10)",
                    [subset("codex","pi").as_json()]).unwrap();
            }
            let insert = |id: &str, status: DeliveryStatus, reason: Option<&str>| {
                db.execute(
                    "INSERT INTO deliveries(id,message_id,room_id,from_peer,target_peer,target_session,session_strategy_json,status,created_at,updated_at,wait_reason)
                     VALUES(?1,'old','R','human','codex','C2',?2,?3,10,10,?4)",
                    params![id,serde_json::to_string(&SessionStrategy::Auto).unwrap(),serde_json::to_string(&status).unwrap(),reason],
                ).unwrap();
            };
            insert("done", DeliveryStatus::Delivered, None);
            insert("cancelled", DeliveryStatus::Cancelled, None);
            if !has_channels {
                insert(
                    "parked",
                    DeliveryStatus::WaitingIdle,
                    Some(LOCAL_PULL_PENDING),
                );
                insert(
                    "claimed",
                    DeliveryStatus::Dispatched,
                    Some(LOCAL_PULL_TAKEN),
                );
            }
        }
        for _ in 0..2 {
            let store = FlockStore::open(dir.path()).unwrap();
            assert!(!store.is_room_ai_handoff_enabled("R").unwrap());
            assert!(store.room_request("R", "old").unwrap().is_none());
            let row = store.get_channel_message("R", "old").unwrap().unwrap();
            assert_eq!(
                row.channel_id,
                if has_channels {
                    "ch-012345abcdef"
                } else {
                    "main"
                }
            );
            assert_eq!(
                store.get_room("R").unwrap().unwrap().summary_rev,
                if has_channels { 12 } else { 0 }
            );
            assert_eq!(
                store.recover_deliveries_on_boot().unwrap().len(),
                usize::from(!has_channels)
            );
            assert_eq!(
                store.get_delivery("done").unwrap().unwrap().status,
                DeliveryStatus::Delivered
            );
            assert_eq!(
                store.get_delivery("cancelled").unwrap().unwrap().status,
                DeliveryStatus::Cancelled
            );
            if !has_channels {
                let pending = store.pending_local_pull("codex").unwrap();
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].id, "parked");
                assert_eq!(
                    store.get_delivery("claimed").unwrap().unwrap().status,
                    DeliveryStatus::Dispatched
                );
            }
        }
    }
}

#[test]
fn early_remote_status_binds_once_and_late_callbacks_cannot_replace_it() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let d = post(&store, "outbound", false);
    let remote = store
        .apply_remote_delivery_status(&d.id, "remote-a", DeliveryStatus::Queued, None, None, None)
        .unwrap()
        .unwrap();
    assert_eq!(remote.status, DeliveryStatus::RemoteWaiting);
    assert!(
        store
            .set_delivery_remote_waiting(&d.id, None, "remote-b", DeliveryStatus::WaitingIdle, None)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .apply_remote_delivery_status(
                &d.id,
                "remote-b",
                DeliveryStatus::Delivered,
                None,
                None,
                None
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), remote);
    let done = store
        .apply_remote_delivery_status(
            &d.id,
            "remote-a",
            DeliveryStatus::Delivered,
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
    assert_eq!(done.status, DeliveryStatus::Delivered);
    assert!(
        store
            .apply_remote_delivery_status(
                &d.id,
                "remote-a",
                DeliveryStatus::Failed,
                None,
                None,
                None
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(store.get_delivery(&d.id).unwrap().unwrap(), done);
}

fn answer(id: &str, parent: &str, content: &str) -> ChatMessage {
    ChatMessage {
        from_peer: "codex".into(),
        from_session: Some("C2".into()),
        content: content.into(),
        reply_to: Some(parent.into()),
        ..message(id)
    }
}

fn back(msg: &ChatMessage) -> DeliveryRecord {
    DeliveryRecord {
        target_session: None,
        session_strategy: SessionStrategy::Auto,
        status: DeliveryStatus::Delivered,
        attempts: 1,
        delivered_at: Some(msg.created_at),
        ..delivery(msg, "human", false)
    }
}

fn explicit(store: &FlockStore, msg: &ChatMessage, purpose: Option<&str>) -> (bool, ChatMessage) {
    let (created, saved, _, _) = store
        .publish_room_request(
            msg,
            Some("main"),
            None,
            "",
            "N",
            &[back(msg)],
            None,
            &flock_store::room_requests::RequestOrigin {
                purpose,
                ..Default::default()
            },
        )
        .unwrap();
    (created, saved)
}

fn fallback(store: &FlockStore, msg: &ChatMessage) -> bool {
    store
        .publish_handoff_reply_with_return(msg, 999, "N", Some(&back(msg)), |_| (vec![], None))
        .unwrap()
        .0
}

fn usage(total_tokens: u64) -> flock_core::TokenUsage {
    flock_core::TokenUsage {
        total_tokens,
        ..Default::default()
    }
}

#[test]
fn t10_late_distinct_final_retains_transcript_but_is_the_only_effective_result() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    post(&store, "a", false);
    post(&store, "b", false);
    let mut native = answer("native", "a", "native transcript");
    native.token_usage = Some(usage(33));
    assert!(fallback(&store, &native));
    assert!(fallback(&store, &answer("other", "b", "native transcript")));
    assert!(
        explicit(
            &store,
            &answer("progress", "a", "checking"),
            Some("progress")
        )
        .0
    );
    let final_msg = answer("last", "a", "final decision");
    assert!(explicit(&store, &final_msg, Some("final")).0);
    assert!(!fallback(
        &store,
        &answer("repeat", "a", "native transcript")
    ));
    let purpose = |id| {
        store
            .room_request("R", id)
            .unwrap()
            .unwrap()
            .purpose
            .unwrap()
    };
    assert_eq!(purpose("last"), "final");
    assert_eq!(purpose("native"), "message");
    assert_eq!(purpose("progress"), "progress");
    assert_eq!(purpose("other"), "answer");
    assert_eq!(
        store.get_message("native").unwrap().unwrap().content,
        native.content
    );
    let tokens = store
        .list_room_messages("R", 10)
        .unwrap()
        .into_iter()
        .filter_map(|m| m.token_usage.map(|u| u.total_tokens))
        .sum::<u64>();
    assert_eq!(tokens, 33);
}

#[test]
fn t10_explicit_final_has_priority_progress_and_questions_do_not_swallow_the_same_text() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    post(&store, "a", false);
    for purpose in ["message", "progress", "question", "handoff"] {
        let msg = answer(purpose, "a", "done");
        assert!(explicit(&store, &msg, Some(purpose)).0);
    }
    let mut native = answer("native", "a", "done");
    native.token_usage = Some(usage(33));
    assert!(fallback(&store, &native));
    let mut duplicate = native.clone();
    duplicate.id = "repeat".into();
    duplicate.token_usage = Some(usage(99));
    assert!(!fallback(&store, &duplicate));
    let (created, saved) = explicit(&store, &answer("late-explicit", "a", "done"), Some("final"));
    assert!(!created);
    assert_eq!(saved.id, "native");
    assert_eq!(saved.token_usage, Some(usage(33)));
    assert_eq!(
        store
            .room_request("R", "native")
            .unwrap()
            .unwrap()
            .purpose
            .as_deref(),
        Some("final")
    );
    assert!(!fallback(
        &store,
        &answer("verbose", "a", "done plus extra output")
    ));
    assert!(
        explicit(
            &store,
            &answer("independent", "a", "done"),
            Some("progress")
        )
        .0
    );
    post(&store, "b", false);
    assert!(explicit(&store, &answer("explicit", "b", "done"), Some("final")).0);
    let mut final_text = answer("auto", "b", "native transcript");
    final_text.token_usage = Some(usage(24));
    assert!(!fallback(&store, &final_text));
    assert_eq!(
        store.get_message("explicit").unwrap().unwrap().token_usage,
        Some(usage(24))
    );
    for id in ["message", "progress", "question", "handoff", "independent"] {
        assert!(
            store
                .get_message(id)
                .unwrap()
                .unwrap()
                .token_usage
                .is_none()
        );
    }
    assert_eq!(store.list_room_messages("R", 50).unwrap().len(), 9);
}

#[test]
fn t10_concurrent_explicit_and_native_replies_have_one_result_and_one_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let first = FlockStore::open(dir.path()).unwrap();
    first.ensure_room(Some("R"), None).unwrap();
    let second = FlockStore::open(dir.path()).unwrap();
    post(&first, "parent", false);
    let barrier = Barrier::new(2);
    let (native, tool) = std::thread::scope(|scope| {
        let native = scope.spawn(|| {
            let mut msg = answer("native", "parent", "done");
            msg.token_usage = Some(usage(18));
            barrier.wait();
            fallback(&first, &msg)
        });
        let tool = scope.spawn(|| {
            let msg = answer("explicit", "parent", "done");
            barrier.wait();
            explicit(&second, &msg, None)
        });
        (native.join().unwrap(), tool.join().unwrap())
    });
    assert_ne!(native, tool.0);
    let history = first.list_room_messages("R", 50).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].id, tool.1.id);
    assert_eq!(history[1].token_usage, Some(usage(18)));
    assert_eq!(
        first
            .list_deliveries_for_messages("R", &["native", "explicit"])
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn t10_usage_requires_exact_return_and_unique_result_in_the_current_attempt() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let source = post(&store, "a", false);
    post(&store, "b", false);
    assert!(explicit(&store, &answer("progress", "a", "done"), Some("progress")).0);
    assert!(explicit(&store, &answer("one", "a", "done"), None).0);
    assert!(explicit(&store, &answer("two", "b", "done"), None).0);
    let attach = |session, source, since| {
        store
            .attach_return_usage("R", source, "codex", session, since, &usage(7))
            .unwrap()
    };
    assert!(!attach(None, "a", 999));
    assert!(!attach(Some("C1"), "a", 999));
    assert!(!attach(Some("C2"), "a", 1001));
    assert!(attach(Some("C2"), "a", 999));
    assert!(!attach(Some("C2"), "a", 999));
    assert_eq!(
        store.get_message("one").unwrap().unwrap().token_usage,
        Some(usage(7))
    );
    assert!(
        store
            .get_message("progress")
            .unwrap()
            .unwrap()
            .token_usage
            .is_none()
    );
    assert!(
        store
            .get_message("two")
            .unwrap()
            .unwrap()
            .token_usage
            .is_none()
    );
    assert!(explicit(&store, &answer("three", "b", "different"), None).0);
    assert!(!attach(Some("C2"), "b", 999));
    let reserved = reserve(&store, &source).unwrap();
    let started = store
        .start_reserved_deliveries(&[reserved])
        .unwrap()
        .unwrap();
    assert_eq!(started[0].attempts, 1);
    assert!(fallback(&store, &answer("new-attempt", "a", "done")));
    assert!(attach(Some("C2"), "a", 999));
}

#[test]
fn native_session_is_serial_while_unrelated_sessions_can_start() {
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("R"), None).unwrap();
    let a = reserve(&store, &post(&store, "a", false)).unwrap();
    let b = reserve(&store, &post(&store, "b", false)).unwrap();
    let msg = message("other");
    let mut third = delivery(&msg, "codex", false);
    third.target_session = Some("C1".into());
    third.session_strategy = SessionStrategy::Existing {
        session_id: "C1".into(),
        fallback_to_new: false,
    };
    store
        .insert_message_and_deliveries(&msg, std::slice::from_ref(&third))
        .unwrap();
    let other = reserve(&store, &third).unwrap();
    let active = store
        .start_reserved_deliveries(&[a])
        .unwrap()
        .unwrap()
        .pop()
        .unwrap();
    assert!(store.session_dispatch_active("codex", "C2").unwrap());
    assert!(
        store
            .start_reserved_deliveries(std::slice::from_ref(&b))
            .unwrap()
            .is_none()
    );
    assert!(store.start_reserved_deliveries(&[other]).unwrap().is_some());
    let done = DeliveryRecord {
        status: DeliveryStatus::Delivered,
        ..active.clone()
    };
    assert!(
        store
            .update_delivery_if_current(&active, &done, false)
            .unwrap()
            .is_some()
    );
    assert!(!store.session_dispatch_active("codex", "C2").unwrap());
    assert!(store.start_reserved_deliveries(&[b]).unwrap().is_some());
}
