//! Compiled against the current checkout by test_room_store_upgrades.py.
use flock_core::{DeliveryStatus, MAIN_CHANNEL_ID, RoomChannelKey, RoomRoundStatus};
use flock_store::{FlockStore, LOCAL_PULL_TAKEN};
use std::path::{Path, PathBuf};

fn verify(dir: &Path, name: &str) {
    let store = FlockStore::open(dir).unwrap();
    let room = store.get_room("R").unwrap().unwrap();
    assert_eq!(room.title, "legacy");
    assert!(!store.is_room_ai_handoff_enabled("R").unwrap());

    let mut pending: Vec<_> = store
        .recover_deliveries_on_boot()
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    pending.sort();
    let expected = match name {
        "pr71" => vec!["pending", "queued"],
        "pr72" => vec!["queued", "subset"],
        _ => vec!["queued"],
    };
    assert_eq!(pending, expected);
    for (id, status) in [
        ("done", DeliveryStatus::Delivered),
        ("cancelled", DeliveryStatus::Cancelled),
        ("failed", DeliveryStatus::Failed),
        ("queued", DeliveryStatus::Queued),
    ] {
        let row = store.get_delivery(id).unwrap().unwrap();
        assert_eq!(row.status, status);
        assert_eq!(row.target_session.as_deref(), Some("C2"));
    }

    let history = store
        .list_room_channel_history("R", Some(MAIN_CHANNEL_ID), 20)
        .unwrap();
    assert_eq!(history.len(), if name == "pr71" { 7 } else { 5 });
    for item in history {
        assert_eq!(item.channel_id, MAIN_CHANNEL_ID);
        assert!(store.room_request("R", &item.message.id).unwrap().is_none());
    }
    let reply = store.get_message("reply").unwrap().unwrap();
    assert_eq!(reply.reply_to.as_deref(), Some("done"));
    assert_eq!(reply.from_session.as_deref(), Some("C2"));
    assert!(
        store
            .list_deliveries_for_message("reply")
            .unwrap()
            .is_empty()
    );

    if name == "pr71" {
        let op = store.get_message_op("human", "op").unwrap().unwrap();
        assert_eq!(op, ("pull".into(), "R".into(), "fingerprint".into()));
        let pull = store.pending_local_pull("codex").unwrap();
        assert_eq!(pull.len(), 1);
        assert_eq!(pull[0].id, "pending");
        let claimed = store.get_delivery("claimed").unwrap().unwrap();
        assert_eq!(claimed.status, DeliveryStatus::Dispatched);
        assert_eq!(claimed.wait_reason.as_deref(), Some(LOCAL_PULL_TAKEN));
        assert!(store.request_is_stopped("stopped").unwrap());
        assert_eq!(
            store.get_delivery("stopped").unwrap().unwrap().status,
            DeliveryStatus::Cancelled
        );
        assert!(store.is_room_paused("paused").unwrap());
    }

    let rounds = store.list_room_rounds("R").unwrap();
    let channels = store.list_room_channels("R").unwrap();
    if name == "pr72" {
        let key = RoomChannelKey::new(&[("N".into(), "pi".into()), ("N".into(), "codex".into())])
            .unwrap();
        let id = std::fs::read_to_string(dir.join("channel")).unwrap();
        assert_eq!(channels.len(), 2);
        assert_eq!(
            store
                .room_channel_by_key("R", &key)
                .unwrap()
                .unwrap()
                .channel_id,
            id
        );
        let history = store.list_room_channel_history("R", Some(&id), 20).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].message.id, "subset");
        assert!(store.room_request("R", "subset").unwrap().is_none());
        assert_eq!(room.summary_rev, 2);
        let summary = room.summary.unwrap();
        assert_eq!(summary.rev, 2);
        assert_eq!(summary.content, "revision 2");
        assert_eq!(summary.source_message_id.as_deref(), Some("done"));
        assert_eq!(rounds.len(), 1);
        assert_eq!(
            rounds[0].round_id,
            std::fs::read_to_string(dir.join("round")).unwrap()
        );
        assert_eq!(rounds[0].status, RoomRoundStatus::Closed);
    } else {
        assert_eq!(channels.len(), 1);
        assert_eq!(room.summary_rev, 0);
        assert!(room.summary.is_none());
        assert!(rounds.is_empty());
    }
}

fn main() {
    let root = PathBuf::from(std::env::args_os().nth(1).unwrap());
    for name in ["master", "pr71", "pr72"] {
        for pass in 1..=2 {
            verify(&root.join(name), name);
            println!("{name} reopen {pass}: OK");
        }
    }
}
