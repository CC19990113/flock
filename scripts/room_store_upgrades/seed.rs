//! Compiled against each historical revision by test_room_store_upgrades.py.
use flock_core::{ChatMessage, DeliveryRecord, DeliveryStatus, SessionStrategy};
use flock_store::FlockStore;
use std::path::PathBuf;

fn message(id: &str) -> ChatMessage {
    ChatMessage {
        id: id.into(),
        room_id: "R".into(),
        from_peer: "human".into(),
        from_session: None,
        content: format!("@codex {id}"),
        reply_to: None,
        hop_count: 0,
        attachments: vec![],
        created_at: 1000,
        token_usage: None,
    }
}

fn delivery(msg: &ChatMessage, id: &str, status: DeliveryStatus) -> DeliveryRecord {
    DeliveryRecord {
        id: id.into(),
        message_id: msg.id.clone(),
        room_id: msg.room_id.clone(),
        from_peer: msg.from_peer.clone(),
        target_peer: "codex".into(),
        target_session: Some("C2".into()),
        session_strategy: SessionStrategy::Existing {
            session_id: "C2".into(),
            fallback_to_new: false,
        },
        status,
        attempts: u32::from(!matches!(
            status,
            DeliveryStatus::Queued | DeliveryStatus::Cancelled
        )),
        last_error: None,
        debounce_until: None,
        next_retry_at: None,
        created_at: msg.created_at,
        updated_at: msg.created_at,
        delivered_at: (status == DeliveryStatus::Delivered).then_some(1001),
        lease_until: None,
        wait_reason: None,
        remote_delivery_id: None,
        remote_status: None,
        remote_wait_reason: None,
        model: None,
    }
}

fn main() {
    let name = env!("CARGO_PKG_NAME")
        .strip_prefix("room-upgrades-")
        .unwrap();
    let dir = PathBuf::from(std::env::args_os().nth(1).unwrap()).join(name);
    let store = FlockStore::open(&dir).unwrap();
    store.ensure_room(Some("R"), Some("legacy")).unwrap();
    for (id, status) in [
        ("done", DeliveryStatus::Delivered),
        ("cancelled", DeliveryStatus::Cancelled),
        ("failed", DeliveryStatus::Failed),
        ("queued", DeliveryStatus::Queued),
    ] {
        let msg = message(id);
        store.insert_message(&msg).unwrap();
        store.insert_delivery(&delivery(&msg, id, status)).unwrap();
    }
    // A historical mention in an AI reply must not become a fresh handoff.
    store
        .insert_message(&ChatMessage {
            from_peer: "codex".into(),
            from_session: Some("C2".into()),
            content: "@pi please review".into(),
            reply_to: Some("done".into()),
            hop_count: 1,
            ..message("reply")
        })
        .unwrap();

    #[cfg(feature = "pr71")]
    {
        use flock_store::{LOCAL_PULL_PENDING, LOCAL_PULL_TAKEN};
        let msg = message("pull");
        let mut pending = delivery(&msg, "pending", DeliveryStatus::Queued);
        pending.wait_reason = Some(LOCAL_PULL_PENDING.into());
        let mut claimed = delivery(&msg, "claimed", DeliveryStatus::Dispatched);
        claimed.wait_reason = Some(LOCAL_PULL_TAKEN.into());
        claimed.target_peer = "pi".into();
        let (created, _, _) = store
            .insert_message_and_deliveries_idempotent(
                &msg,
                &[pending, claimed],
                "human",
                "op",
                "fingerprint",
            )
            .unwrap();
        assert!(created);
        let stopped = message("stopped");
        store
            .insert_message_and_deliveries(
                &stopped,
                &[delivery(&stopped, "stopped", DeliveryStatus::Queued)],
            )
            .unwrap();
        assert_eq!(store.stop_request("stopped").unwrap().unwrap().len(), 1);
        store.ensure_room(Some("paused"), None).unwrap();
        store.set_room_paused("paused", true).unwrap();
    }

    #[cfg(feature = "pr72")]
    {
        use flock_core::{RoomChannelKey, RoomSummary};
        store
            .set_room_members("R", &["codex".into(), "pi".into()])
            .unwrap();
        let key = RoomChannelKey::new(&[("N".into(), "codex".into()), ("N".into(), "pi".into())])
            .unwrap();
        let msg = message("subset");
        let channel = store
            .publish_message_with_deliveries(
                &msg,
                None,
                Some(&key),
                "codex/pi",
                "N",
                &[delivery(&msg, "subset", DeliveryStatus::Queued)],
            )
            .unwrap();
        std::fs::write(dir.join("channel"), channel).unwrap();
        let round = store
            .claim_room_round("R", "done", "review", &[("N", "codex"), ("N", "pi")], "pi")
            .unwrap()
            .round;
        store
            .close_round("R", &round.round_id, "pi", Some(round.authority_epoch))
            .unwrap();
        std::fs::write(dir.join("round"), &round.round_id).unwrap();
        for rev in 0..2 {
            let summary = RoomSummary {
                content: format!("revision {}", rev + 1),
                conclusion: Some("ready".into()),
                completed: vec![],
                open_issues: vec![],
                next_steps: vec![],
                updated_by: "pi".into(),
                updated_at: 1002,
                source_message_id: Some("done".into()),
                rev: 0,
                idempotency_key: None,
            };
            store
                .set_room_summary("R", summary, Some(rev), Some(0))
                .unwrap();
        }
    }
}
