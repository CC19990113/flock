use flock_core::{
    InboundWebhook, InboundWebhookAction, OutboundWebhook, SessionStrategy, WebhookDeliveryLog,
    WebhookDeliveryStatus, WebhookEventKind, WebhookRetryPolicy,
};
use flock_store::FlockStore;
use std::collections::BTreeMap;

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
