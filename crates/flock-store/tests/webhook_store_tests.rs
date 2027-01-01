use flock_core::{
    InboundWebhook, InboundWebhookAction, OutboundWebhook, SessionStrategy, WebhookDeliveryLog,
    WebhookDeliveryStatus, WebhookEventKind, WebhookRetryPolicy,
};
use flock_store::FlockStore;
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use tempfile::TempDir;

#[test]
fn outbound_and_delivery_logs_crud_and_cascade_delete() {
    let store = FlockStore::open_in_memory().expect("in-memory store");
    let mut headers = BTreeMap::new();
    headers.insert("X-Env".to_string(), "ci".to_string());

    let hook = OutboundWebhook {
        id: "wh_out_test1".to_string(),
        name: "CI Hook".to_string(),
        url: "http://127.0.0.1:18080/hook".to_string(),
        enabled: true,
        events: vec![
            WebhookEventKind::RoomMessageCreated,
            WebhookEventKind::DeliveryFailed,
        ],
        signing_secret: Some("unit-test-signing-input".to_string()),
        headers,
        retry_policy: WebhookRetryPolicy {
            max_retries: 2,
            initial_backoff_ms: 100,
            timeout_ms: 2_000,
        },
        created_at: 1000,
        updated_at: 1000,
    };

    store.upsert_outbound_webhook(&hook).expect("upsert");
    let fetched = store
        .get_outbound_webhook("wh_out_test1")
        .expect("get")
        .expect("exists");
    assert_eq!(fetched.name, "CI Hook");
    assert_eq!(fetched.events.len(), 2);
    assert_eq!(fetched.headers.get("X-Env").map(String::as_str), Some("ci"));
    assert_eq!(fetched.retry_policy.max_retries, 2);

    for i in 0..3 {
        let log = WebhookDeliveryLog {
            id: format!("del_{i}"),
            webhook_id: hook.id.clone(),
            event: "room.message.created".to_string(),
            status: if i == 2 {
                WebhookDeliveryStatus::Delivered
            } else {
                WebhookDeliveryStatus::Failed
            },
            http_status: Some(if i == 2 { 200 } else { 502 }),
            duration_ms: 12 + i,
            attempts: (i + 1) as u32,
            error_summary: if i == 2 {
                None
            } else {
                Some("HTTP 502".to_string())
            },
            created_at: 1000 + i as i64,
        };
        store.insert_webhook_delivery_log(&log).expect("insert log");
    }

    let logs = store
        .list_webhook_delivery_logs(Some(&hook.id), 10)
        .expect("list logs");
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0].id, "del_2");
    assert_eq!(logs[0].status, WebhookDeliveryStatus::Delivered);

    assert!(store.delete_outbound_webhook(&hook.id).expect("delete"));
    assert!(store.get_outbound_webhook(&hook.id).expect("get after delete").is_none());
    let remaining = store
        .list_webhook_delivery_logs(Some(&hook.id), 10)
        .expect("list after cascade");
    assert!(remaining.is_empty());
}

fn retention_store(dir: &TempDir, webhook_ids: &[&str]) -> (FlockStore, Connection) {
    let store = FlockStore::open(dir.path()).expect("open store");
    for &id in webhook_ids {
        store
            .upsert_outbound_webhook(&OutboundWebhook {
                id: id.to_string(),
                name: id.to_string(),
                url: "local".to_string(),
                enabled: true,
                events: Vec::new(),
                signing_secret: None,
                headers: BTreeMap::new(),
                retry_policy: WebhookRetryPolicy::default(),
                created_at: 1,
                updated_at: 1,
            })
            .expect("create webhook");
    }
    let conn = Connection::open(dir.path().join("flock.db")).expect("open database");
    (store, conn)
}

fn delivery_log(webhook_id: &str, index: usize) -> WebhookDeliveryLog {
    WebhookDeliveryLog {
        id: format!("{webhook_id}-{index:03}"),
        webhook_id: webhook_id.to_string(),
        event: "message".to_string(),
        status: WebhookDeliveryStatus::Delivered,
        http_status: Some(200),
        duration_ms: 1,
        attempts: 1,
        error_summary: None,
        created_at: 1,
    }
}

fn fill_delivery_history(store: &FlockStore, webhook_id: &str) {
    // Equal timestamps, with IDs decreasing as newer rows arrive.
    for index in (1..=500).rev() {
        store
            .insert_webhook_delivery_log(&delivery_log(webhook_id, index))
            .expect("insert history");
    }
}

// The public list is capped at 500 and would hide an extra committed row.
fn stored_delivery_ids(conn: &Connection, webhook_id: &str) -> Vec<String> {
    conn.prepare("SELECT id FROM webhook_delivery_logs WHERE webhook_id = ?1 ORDER BY id")
        .expect("prepare stored IDs")
        .query_map([webhook_id], |row| row.get(0))
        .expect("query stored IDs")
        .collect::<rusqlite::Result<_>>()
        .expect("read stored IDs")
}

#[test]
fn delivery_log_retention_breaks_ties_by_insertion_order_and_isolates_webhooks() {
    let dir = TempDir::new().expect("temp dir");
    let (store, conn) = retention_store(&dir, &["alpha", "beta"]);
    store
        .insert_webhook_delivery_log(&delivery_log("beta", 1))
        .expect("insert older neighbor");
    fill_delivery_history(&store, "alpha");
    store
        .insert_webhook_delivery_log(&delivery_log("beta", 0))
        .expect("insert newer neighbor");
    store
        .insert_webhook_delivery_log(&delivery_log("alpha", 0))
        .expect("insert newest log");

    let expected: Vec<_> = (0..500).map(|i| format!("alpha-{i:03}")).collect();
    assert_eq!(stored_delivery_ids(&conn, "alpha"), expected);
    assert_eq!(stored_delivery_ids(&conn, "beta"), ["beta-000", "beta-001"]);
    for _ in 0..2 {
        let ids: Vec<_> = store
            .list_webhook_delivery_logs(Some("alpha"), 500)
            .expect("list retained logs")
            .into_iter()
            .map(|log| log.id)
            .collect();
        assert_eq!(ids, expected);
    }

    assert!(store.delete_outbound_webhook("alpha").expect("delete webhook"));
    assert!(stored_delivery_ids(&conn, "alpha").is_empty());
    assert_eq!(stored_delivery_ids(&conn, "beta"), ["beta-000", "beta-001"]);
}

#[test]
fn delivery_log_prune_failure_rolls_back() {
    let dir = TempDir::new().expect("temp dir");
    let (store, conn) = retention_store(&dir, &["alpha"]);
    fill_delivery_history(&store, "alpha");
    let before = stored_delivery_ids(&conn, "alpha");
    assert_eq!(before.len(), 500);
    conn.execute_batch(
        "CREATE TRIGGER block_prune BEFORE DELETE ON webhook_delivery_logs
         WHEN OLD.webhook_id = 'alpha'
         BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .expect("block pruning");

    let next = delivery_log("alpha", 0);
    assert!(store.insert_webhook_delivery_log(&next).is_err());
    let after = stored_delivery_ids(&conn, "alpha");
    assert_eq!(after.len(), 500);
    assert_eq!(after, before);

    conn.execute_batch("DROP TRIGGER block_prune")
        .expect("allow pruning");
    store
        .insert_webhook_delivery_log(&next)
        .expect("retry insert");
    let retained = stored_delivery_ids(&conn, "alpha");
    assert_eq!(retained.len(), 500);
    assert_eq!(retained[0], next.id);
    assert_eq!(retained[1..], before[..499]);
}

#[test]
fn inbound_webhook_crud_and_last_triggered() {
    let store = FlockStore::open_in_memory().expect("in-memory store");
    let hook = InboundWebhook {
        id: "wh_in_test1".to_string(),
        name: "Deploy Trigger".to_string(),
        enabled: true,
        token_hash: "hex-digest-value-for-test".to_string(),
        token_prefix: "fwh_testpref".to_string(),
        signing_secret: Some("unit-test-inbound-input".to_string()),
        action: InboundWebhookAction::CreateGoal,
        default_peer_id: Some("chatgpt".to_string()),
        default_room_id: Some("room-1".to_string()),
        default_cwd: Some("/tmp/repo".to_string()),
        default_session_strategy: Some(SessionStrategy::New {
            title: Some("Inbound".to_string()),
            cwd: Some("/tmp/repo".to_string()),
        }),
        default_model: Some("model-default".to_string()),
        allow_model_override: true,
        created_at: 2000,
        updated_at: 2000,
        last_triggered_at: None,
    };

    store.upsert_inbound_webhook(&hook).expect("upsert inbound");
    let fetched = store
        .get_inbound_webhook("wh_in_test1")
        .expect("get inbound")
        .expect("exists");
    assert_eq!(fetched.action, InboundWebhookAction::CreateGoal);
    assert!(fetched.allow_model_override);
    assert_eq!(fetched.default_model.as_deref(), Some("model-default"));
    assert_eq!(fetched.last_triggered_at, None);

    store
        .touch_inbound_webhook_triggered("wh_in_test1", 3456)
        .expect("touch");
    let touched = store
        .get_inbound_webhook("wh_in_test1")
        .expect("get touched")
        .expect("exists");
    assert_eq!(touched.last_triggered_at, Some(3456));

    assert!(store.delete_inbound_webhook("wh_in_test1").expect("delete"));
    assert!(store.list_inbound_webhooks().expect("list").is_empty());
}

#[test]
fn outbound_events_decode_strictly_and_empty_events_remain_valid() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let hook = OutboundWebhook {
        id: "out_empty_events".to_string(),
        name: "Empty events".to_string(),
        url: "local-endpoint".to_string(),
        enabled: true,
        events: Vec::new(),
        signing_secret: None,
        headers: BTreeMap::new(),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 1,
        updated_at: 1,
    };

    store.upsert_outbound_webhook(&hook).expect("upsert");
    let fetched = store
        .get_outbound_webhook(&hook.id)
        .expect("get")
        .expect("exists");
    assert!(fetched.events.is_empty());

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE outbound_webhooks SET events_json = ?1 WHERE id = ?2",
        params!["[", hook.id],
    )
    .expect("corrupt events");

    assert!(store.get_outbound_webhook(&hook.id).is_err());
}

#[test]
fn webhook_store_rejects_corrupt_json_and_unknown_enum_values() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let hook = OutboundWebhook {
        id: "out_config_checks".to_string(),
        name: "Config checks".to_string(),
        url: "local-endpoint".to_string(),
        enabled: true,
        events: vec![WebhookEventKind::RoomMessageCreated],
        signing_secret: None,
        headers: BTreeMap::new(),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 1,
        updated_at: 1,
    };
    store.upsert_outbound_webhook(&hook).expect("upsert");

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    for (column, value) in [
        ("headers_json", "["),
        ("retry_policy_json", "["),
        ("events_json", "[\"unknown.event\"]"),
    ] {
        conn.execute(
            &format!("UPDATE outbound_webhooks SET {column} = ?1 WHERE id = ?2"),
            params![value, hook.id],
        )
        .expect("corrupt outbound field");
        assert!(store.get_outbound_webhook(&hook.id).is_err(), "{column}");
        conn.execute(
            &format!("UPDATE outbound_webhooks SET {column} = ?1 WHERE id = ?2"),
            params![match column {
                "headers_json" => "{}",
                "retry_policy_json" => "{}",
                _ => "[\"room.message.created\"]",
            }, hook.id],
        )
        .expect("restore outbound field");
    }

    let log = WebhookDeliveryLog {
        id: "delivery_status_check".to_string(),
        webhook_id: hook.id.clone(),
        event: "room.message.created".to_string(),
        status: WebhookDeliveryStatus::Delivered,
        http_status: Some(200),
        duration_ms: 1,
        attempts: 1,
        error_summary: None,
        created_at: 2,
    };
    store.insert_webhook_delivery_log(&log).expect("insert log");
    conn.execute(
        "UPDATE webhook_delivery_logs SET status = ?1 WHERE id = ?2",
        params!["unknown", log.id],
    )
    .expect("corrupt delivery status");
    assert!(store.list_webhook_delivery_logs(Some(&hook.id), 10).is_err());
}

#[test]
fn inbound_store_rejects_unknown_action_and_corrupt_session_strategy() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let hook = InboundWebhook {
        id: "in_config_checks".to_string(),
        name: "Inbound config checks".to_string(),
        enabled: true,
        token_hash: "digest-value".to_string(),
        token_prefix: "prefix".to_string(),
        signing_secret: None,
        action: InboundWebhookAction::SendMessage,
        default_peer_id: None,
        default_room_id: None,
        default_cwd: None,
        default_session_strategy: Some(SessionStrategy::Auto),
        default_model: None,
        allow_model_override: false,
        created_at: 1,
        updated_at: 1,
        last_triggered_at: None,
    };
    store.upsert_inbound_webhook(&hook).expect("upsert");

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE inbound_webhooks SET action = ?1 WHERE id = ?2",
        params!["unknown_action", hook.id],
    )
    .expect("corrupt action");
    assert!(store.get_inbound_webhook(&hook.id).is_err());

    conn.execute(
        "UPDATE inbound_webhooks SET action = ?1, default_session_strategy_json = ?2 WHERE id = ?3",
        params!["send_message", "{", hook.id],
    )
    .expect("corrupt strategy");
    assert!(store.get_inbound_webhook(&hook.id).is_err());
}

#[test]
fn tolerant_outbound_listing_keeps_healthy_rows_and_reports_bad_row_id() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    for (id, created_at) in [("out_healthy", 1), ("out_corrupt", 2)] {
        store
            .upsert_outbound_webhook(&OutboundWebhook {
                id: id.to_string(),
                name: id.to_string(),
                url: "local-endpoint".to_string(),
                enabled: true,
                events: Vec::new(),
                signing_secret: None,
                headers: BTreeMap::new(),
                retry_policy: WebhookRetryPolicy::default(),
                created_at,
                updated_at: created_at,
            })
            .expect("upsert");
    }

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE outbound_webhooks SET headers_json = ?1 WHERE id = ?2",
        params!["[", "out_corrupt"],
    )
    .expect("corrupt headers");

    let (hooks, issues) = store
        .list_outbound_webhooks_tolerant()
        .expect("tolerant listing");
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].id, "out_healthy");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].id, "out_corrupt");
    assert_eq!(issues[0].field, "headers");
}
