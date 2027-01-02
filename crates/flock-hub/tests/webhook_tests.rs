use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, HeaderValue, StatusCode, header::RETRY_AFTER},
    routing::post,
};
use flock_core::{
    ChannelMessage, ChatMessage, OutboundWebhook, WEBHOOK_DELIVERY_HEADER, WEBHOOK_EVENT_HEADER,
    WEBHOOK_SIGNATURE_HEADER, WEBHOOK_TEST_EVENT, WEBHOOK_TOKEN_HEADER, WebhookDeliveryLog,
    WebhookDeliveryStatus, WebhookRetryPolicy, WsUiEvent,
};
use flock_hub::{
    HubState, build_router,
    webhook::{WebhookRuntime, deliver_outbound, format_signature_header, verify_signature_header},
};
use flock_store::FlockStore;
use reqwest::Client;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct MockServer {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct CapturedCall {
    headers: HeaderMap,
    body: Bytes,
}

async fn start_hub() -> (TempDir, Arc<HubState>, String, String, String, JoinHandle<()>) {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let admin_cred = format!("adm_{}", Uuid::new_v4().simple());
    let peer_cred = format!("pr_{}", Uuid::new_v4().simple());
    let state = HubState::with_tokens(
        store,
        Some(peer_cred.clone()),
        Some(admin_cred.clone()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hub");
    let addr = listener.local_addr().expect("local addr");
    let app = build_router(Arc::clone(&state)).into_make_service_with_connect_info::<SocketAddr>();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).into_future().await;
    });
    (
        dir,
        state,
        format!("http://{addr}"),
        admin_cred,
        peer_cred,
        task,
    )
}

async fn spawn_receiver(
    fail_first: usize,
    fail_status: StatusCode,
) -> (MockServer, Arc<Mutex<Vec<CapturedCall>>>, Arc<AtomicUsize>) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(AtomicUsize::new(0));
    let cap_clone = Arc::clone(&captured);
    let cnt_clone = Arc::clone(&counter);

    let app = Router::new().route(
        "/hook",
        post(move |headers: HeaderMap, body: Bytes| {
            let cap = Arc::clone(&cap_clone);
            let cnt = Arc::clone(&cnt_clone);
            async move {
                let idx = cnt.fetch_add(1, Ordering::SeqCst);
                cap.lock().await.push(CapturedCall { headers, body });
                if idx < fail_first {
                    (fail_status, Json(json!({ "ok": false })))
                } else {
                    (StatusCode::OK, Json(json!({ "ok": true })))
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).into_future().await;
    });
    (
        MockServer {
            url: format!("http://{addr}/hook"),
            task,
        },
        captured,
        counter,
    )
}

async fn deliver_to_loopback(addr: SocketAddr, max_retries: u32) -> WebhookDeliveryLog {
    let store = FlockStore::open_in_memory().unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let hook = OutboundWebhook {
        id: "receiver".into(),
        name: "Receiver".into(),
        url: format!("http://{addr}/"),
        enabled: true,
        events: Vec::new(),
        signing_secret: None,
        headers: Default::default(),
        retry_policy: WebhookRetryPolicy {
            max_retries,
            initial_backoff_ms: 50,
            timeout_ms: 500,
        },
        created_at: 0,
        updated_at: 0,
    };
    store.upsert_outbound_webhook(&hook).unwrap();
    let delivery = deliver_outbound(&store, &client, &hook, WEBHOOK_TEST_EVENT, json!({})).await;
    let logs = store.list_webhook_delivery_logs(Some(&hook.id), 2).unwrap();
    assert!(logs.as_slice() == std::slice::from_ref(&delivery));
    delivery
}

async fn deliver_with_retry_responses(
    responses: [(StatusCode, Option<&'static str>); 3],
) -> (WebhookDeliveryLog, [Duration; 2]) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::clone(&arrivals);
    let app = Router::new().route(
        "/",
        post(move || {
            let received = Arc::clone(&received);
            async move {
                let mut times = received.lock().await;
                let (status, retry_after) = responses[times.len()];
                times.push(Instant::now());
                let mut headers = HeaderMap::new();
                if let Some(value) = retry_after {
                    headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
                }
                (status, headers, ())
            }
        }),
    );
    let task = tokio::spawn(axum::serve(listener, app).into_future());
    let delivery = deliver_to_loopback(addr, 2).await;
    task.abort();

    let times = arrivals.lock().await;
    assert_eq!(times.len(), 3);
    (delivery, [times[1] - times[0], times[2] - times[1]])
}

#[tokio::test]
async fn outbound_webhook_honors_retry_after_on_429_and_503() {
    let (delivery, delays) = deliver_with_retry_responses([
        (StatusCode::TOO_MANY_REQUESTS, Some("1")),
        (StatusCode::SERVICE_UNAVAILABLE, Some("1")),
        (StatusCode::OK, None),
    ])
    .await;

    assert_eq!(delivery.status, WebhookDeliveryStatus::Delivered);
    assert_eq!(delivery.attempts, 3);
    assert_eq!(delivery.http_status, Some(200));
    assert!(delivery.error_summary.is_none());
    for delay in delays {
        assert!(delay >= Duration::from_secs(1), "retry after {delay:?}");
    }
}

#[tokio::test]
async fn outbound_webhook_falls_back_to_backoff_and_exhausts_retries() {
    let (delivery, delays) = deliver_with_retry_responses([
        (StatusCode::SERVICE_UNAVAILABLE, Some("later")),
        (StatusCode::REQUEST_TIMEOUT, Some("0")),
        (StatusCode::SERVICE_UNAVAILABLE, Some("1")),
    ])
    .await;

    assert_eq!(delivery.status, WebhookDeliveryStatus::Failed);
    assert_eq!(delivery.attempts, 3);
    assert_eq!(delivery.http_status, Some(503));
    assert!(delays[0] >= Duration::from_millis(50));
    assert!(delays[1] >= Duration::from_millis(100));
}

#[tokio::test]
async fn outbound_webhook_timeout_clears_previous_http_status() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let app = Router::new().route(
        "/",
        post(move || {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                if attempt == 0 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    std::future::pending().await
                }
            }
        }),
    );
    let task = tokio::spawn(axum::serve(listener, app).into_future());
    let delivery = deliver_to_loopback(addr, 1).await;
    task.abort();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(delivery.status, WebhookDeliveryStatus::Failed);
    assert_eq!(delivery.attempts, 2);
    assert_eq!(delivery.http_status, None);
    assert_eq!(
        delivery.error_summary.as_deref(),
        Some("request timed out after 500ms")
    );
}

#[tokio::test]
async fn outbound_webhook_connection_error_omits_destination() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let receiver = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        // Close after the request arrives, without sending an HTTP response.
        stream.readable().await.unwrap();
    });
    let delivery = deliver_to_loopback(addr, 0).await;

    assert_eq!(delivery.status, WebhookDeliveryStatus::Failed);
    assert_eq!(delivery.attempts, 1);
    assert_eq!(delivery.http_status, None);
    let summary = delivery.error_summary.as_deref().unwrap();
    assert!(!summary.contains(&addr.ip().to_string()));
    assert!(summary == "request failed");
    receiver.await.unwrap();
}

#[tokio::test]
async fn outbound_webhook_signs_retries_logs_and_masks_secret() {
    let (_dir, state, base_url, admin_cred, peer_cred, hub_task) = start_hub().await;
    let (mock, captured, counter) = spawn_receiver(2, StatusCode::INTERNAL_SERVER_ERROR).await;
    let client = Client::new();
    let signing_input = format!("hmac_test_{}", Uuid::new_v4().simple());

    // Peer role must be denied access to webhook management endpoints.
    let denied = client
        .get(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&peer_cred)
        .send()
        .await
        .expect("peer request");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // Create outbound webhook with retry policy and custom header.
    let create_resp = client
        .post(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "CI Retry Test",
            "url": mock.url,
            "enabled": true,
            "events": ["room.message.created"],
            "signing_secret": signing_input,
            "headers": { "X-Flock-Demo-Label": "alpha" },
            "retry_policy": {
                "max_retries": 3,
                "initial_backoff_ms": 50,
                "timeout_ms": 2000
            }
        }))
        .send()
        .await
        .expect("create outbound");
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_text = create_resp.text().await.expect("body");
    assert!(
        !created_text.contains(&signing_input),
        "API response must never leak signing secret"
    );
    let created: Value = serde_json::from_str(&created_text).expect("json");
    let hook_id = created["id"].as_str().expect("id").to_string();
    assert_eq!(created["has_signing_secret"], json!(true));

    // Trigger manual test delivery (fails twice with 500, succeeds on 3rd attempt).
    let test_resp = client
        .post(format!("{base_url}/api/webhooks/outbound/{hook_id}/test"))
        .bearer_auth(&admin_cred)
        .send()
        .await
        .expect("test outbound");
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_json: Value = test_resp.json().await.expect("json");
    assert_eq!(test_json["delivery"]["status"], json!("delivered"));
    assert_eq!(test_json["delivery"]["attempts"], json!(3));
    assert_eq!(test_json["delivery"]["http_status"], json!(200));
    assert_eq!(counter.load(Ordering::SeqCst), 3);

    // Retries must preserve the delivery identity and the exact signed bytes.
    let delivery_id = test_json["delivery"]["id"].as_str().expect("delivery id");
    assert!(!delivery_id.is_empty());
    let calls = captured.lock().await;
    assert_eq!(calls.len(), 3);
    for call in calls.iter() {
        let header = |name| call.headers.get(name).and_then(|v| v.to_str().ok());
        assert_eq!(header(WEBHOOK_EVENT_HEADER), Some("webhook.test"));
        assert_eq!(header("x-flock-demo-label"), Some("alpha"));
        assert_eq!(header(WEBHOOK_DELIVERY_HEADER), Some(delivery_id));
        assert!(call.body == calls[0].body);
        let envelope: Value = serde_json::from_slice(&call.body).expect("webhook envelope");
        assert_eq!(envelope["id"].as_str(), Some(delivery_id));
        let verified = header(WEBHOOK_SIGNATURE_HEADER)
            .is_some_and(|value| verify_signature_header(&signing_input, &call.body, value));
        assert!(verified);
    }
    drop(calls);

    // Trigger via broadcast_ui event hook (non-blocking async dispatch).
    let before = counter.load(Ordering::SeqCst);
    state.broadcast_ui(WsUiEvent::MessageCreated(ChannelMessage {
        message: ChatMessage {
            id: "msg-wh-1".to_string(),
            room_id: "room-wh-1".to_string(),
            from_peer: "codex".to_string(),
            from_session: None,
            content: "hello outbound".to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: 12345,
            token_usage: None,
        },
        channel_id: flock_core::MAIN_CHANNEL_ID.to_owned(),
    }));

    // Wait briefly for detached background delivery task to finish.
    let mut observed = false;
    for _ in 0..40 {
        if counter.load(Ordering::SeqCst) > before {
            observed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(observed, "broadcast_ui should trigger outbound webhook");

    let logs_resp = client
        .get(format!(
            "{base_url}/api/webhooks/outbound/{hook_id}/deliveries"
        ))
        .bearer_auth(&admin_cred)
        .send()
        .await
        .expect("deliveries");
    assert_eq!(logs_resp.status(), StatusCode::OK);
    let logs: Vec<Value> = logs_resp.json().await.expect("logs json");
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0]["event"], json!("room.message.created"));

    hub_task.abort();
}

#[tokio::test]
async fn outbound_webhook_rejects_case_insensitive_duplicate_headers() {
    let (_dir, _state, base_url, admin_cred, _peer_cred, hub_task) = start_hub().await;
    let client = Client::new();

    let response = client
        .post(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Duplicate header test",
            "url": format!("{base_url}/receiver"),
            "headers": {
                "X-Flock-Demo-Label": "alpha",
                "x-flock-demo-label": "beta"
            }
        }))
        .send()
        .await
        .expect("create duplicate header webhook");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.text().await.expect("duplicate header response");
    assert!(!body.contains("alpha"));
    assert!(!body.contains("beta"));

    let listed: Vec<Value> = client
        .get(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&admin_cred)
        .send()
        .await
        .expect("list outbound webhooks")
        .json()
        .await
        .expect("list outbound webhooks json");
    assert!(listed.is_empty());

    hub_task.abort();
}

#[tokio::test]
async fn outbound_webhook_rejects_invalid_header_value() {
    let (_dir, _state, base_url, admin_cred, _peer_cred, hub_task) = start_hub().await;
    let client = Client::new();
    let invalid_value = format!("alpha{}omega", '\u{000b}');

    let response = client
        .post(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Invalid header value test",
            "url": format!("{base_url}/receiver"),
            "headers": { "X-Flock-Demo-Label": invalid_value }
        }))
        .send()
        .await
        .expect("create invalid header webhook");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.text().await.expect("invalid header response");
    assert!(!body.contains("alpha"));
    assert!(!body.contains("omega"));

    hub_task.abort();
}

#[tokio::test]
async fn outbound_webhook_invalid_stored_header_fails_closed_without_leaking_value() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let (mock, _captured, counter) = spawn_receiver(0, StatusCode::OK).await;
    let hook = OutboundWebhook {
        id: "out_invalid_stored_header".to_string(),
        name: "Invalid stored header".to_string(),
        url: mock.url.clone(),
        enabled: true,
        events: Vec::new(),
        signing_secret: None,
        headers: std::collections::BTreeMap::from([(
            "X-Flock-Demo-Label".to_string(),
            "alpha".to_string(),
        )]),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 1,
        updated_at: 1,
    };
    store.upsert_outbound_webhook(&hook).expect("valid upsert");

    let invalid_value = format!("alpha{}omega", '\u{000b}');
    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE outbound_webhooks SET headers_json = ?1 WHERE id = ?2",
        params![
            serde_json::to_string(&json!({ "X-Flock-Demo-Label": invalid_value }))
                .expect("headers json"),
            hook.id
        ],
    )
    .expect("corrupt stored headers");

    let stored = store
        .get_outbound_webhook("out_invalid_stored_header")
        .expect("load stored webhook")
        .expect("stored webhook");
    let client = Client::builder().no_proxy().build().expect("client");
    let delivery = deliver_outbound(&store, &client, &stored, WEBHOOK_TEST_EVENT, json!({})).await;

    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(delivery.status, WebhookDeliveryStatus::Failed);
    assert_eq!(delivery.attempts, 0);
    assert_eq!(delivery.http_status, None);
    assert_eq!(
        delivery.error_summary.as_deref(),
        Some("invalid stored custom header configuration")
    );
    let summary = delivery.error_summary.as_deref().unwrap();
    assert!(!summary.contains("alpha"));
    assert!(!summary.contains("omega"));
    assert!(!summary.contains(&mock.url));
}

#[tokio::test]
async fn outbound_webhook_stops_immediately_on_non_retryable_4xx() {
    let (_dir, _state, base_url, admin_cred, _peer_cred, hub_task) = start_hub().await;
    let (mock, _captured, counter) = spawn_receiver(5, StatusCode::BAD_REQUEST).await;
    let client = Client::new();

    let created: Value = client
        .post(format!("{base_url}/api/webhooks/outbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Fail Fast 400",
            "url": mock.url,
            "enabled": true,
            "events": ["delivery.failed"],
            "retry_policy": {
                "max_retries": 3,
                "initial_backoff_ms": 50,
                "timeout_ms": 2000
            }
        }))
        .send()
        .await
        .expect("create")
        .json()
        .await
        .expect("json");
    let hook_id = created["id"].as_str().expect("id");

    let test_json: Value = client
        .post(format!("{base_url}/api/webhooks/outbound/{hook_id}/test"))
        .bearer_auth(&admin_cred)
        .send()
        .await
        .expect("test")
        .json()
        .await
        .expect("json");
    assert_eq!(test_json["delivery"]["status"], json!("failed"));
    assert_eq!(test_json["delivery"]["http_status"], json!(400));
    assert_eq!(test_json["delivery"]["attempts"], json!(1));
    assert_eq!(counter.load(Ordering::SeqCst), 1);

    hub_task.abort();
}

#[tokio::test]
async fn runtime_startup_skips_corrupt_row_and_keeps_healthy_row() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let (mock, _captured, counter) = spawn_receiver(0, StatusCode::OK).await;
    let healthy = OutboundWebhook {
        id: "out_startup_healthy".to_string(),
        name: "Healthy startup row".to_string(),
        url: mock.url.clone(),
        enabled: true,
        events: vec![flock_core::WebhookEventKind::RoomMessageCreated],
        signing_secret: None,
        headers: Default::default(),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 1,
        updated_at: 1,
    };
    let corrupt = OutboundWebhook {
        id: "out_startup_corrupt".to_string(),
        name: "Corrupt startup row".to_string(),
        url: mock.url.clone(),
        enabled: true,
        events: Vec::new(),
        signing_secret: None,
        headers: Default::default(),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 2,
        updated_at: 2,
    };
    store.upsert_outbound_webhook(&healthy).expect("healthy upsert");
    store.upsert_outbound_webhook(&corrupt).expect("corrupt upsert");

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE outbound_webhooks SET events_json = ?1 WHERE id = ?2",
        params!["[", corrupt.id],
    )
    .expect("corrupt events");

    let runtime = Arc::new(WebhookRuntime::from_store(&store));
    let client = Client::new();
    runtime.dispatch_ui_event(
        &store,
        &client,
        &WsUiEvent::MessageCreated(ChannelMessage {
            message: ChatMessage {
                id: "msg_startup".to_string(),
                room_id: "room_startup".to_string(),
                from_peer: "peer".to_string(),
                from_session: None,
                content: "startup".to_string(),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: 1,
                token_usage: None,
            },
            channel_id: flock_core::MAIN_CHANNEL_ID.to_owned(),
        }),
    );
    for _ in 0..40 {
        if counter.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn runtime_reload_replaces_cache_with_healthy_rows_only() {
    let dir = TempDir::new().expect("tempdir");
    let store = FlockStore::open(dir.path()).expect("store");
    let (old_mock, _old_captured, old_counter) = spawn_receiver(0, StatusCode::OK).await;
    let (new_mock, _new_captured, new_counter) = spawn_receiver(0, StatusCode::OK).await;
    let old_hook = OutboundWebhook {
        id: "out_reload_old".to_string(),
        name: "Old row".to_string(),
        url: old_mock.url.clone(),
        enabled: true,
        events: vec![flock_core::WebhookEventKind::RoomMessageCreated],
        signing_secret: None,
        headers: Default::default(),
        retry_policy: WebhookRetryPolicy::default(),
        created_at: 1,
        updated_at: 1,
    };
    store.upsert_outbound_webhook(&old_hook).expect("old upsert");
    let runtime = Arc::new(WebhookRuntime::from_store(&store));

    let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
    conn.execute(
        "UPDATE outbound_webhooks SET events_json = ?1 WHERE id = ?2",
        params!["[", old_hook.id],
    )
    .expect("corrupt old row");
    store
        .upsert_outbound_webhook(&OutboundWebhook {
            id: "out_reload_new".to_string(),
            name: "New row".to_string(),
            url: new_mock.url.clone(),
            enabled: true,
            events: vec![flock_core::WebhookEventKind::RoomMessageCreated],
            signing_secret: None,
            headers: Default::default(),
            retry_policy: WebhookRetryPolicy::default(),
            created_at: 2,
            updated_at: 2,
        })
        .expect("new upsert");

    runtime.reload_from_store(&store);
    let client = Client::new();
    runtime.dispatch_ui_event(
        &store,
        &client,
        &WsUiEvent::MessageCreated(ChannelMessage {
            message: ChatMessage {
                id: "msg_reload".to_string(),
                room_id: "room_reload".to_string(),
                from_peer: "peer".to_string(),
                from_session: None,
                content: "reload".to_string(),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: 1,
                token_usage: None,
            },
            channel_id: flock_core::MAIN_CHANNEL_ID.to_owned(),
        }),
    );
    for _ in 0..40 {
        if new_counter.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(new_counter.load(Ordering::SeqCst), 1);
    assert_eq!(old_counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn runtime_empty_events_subscribes_to_all_events() {
    let store = FlockStore::open_in_memory().expect("store");
    let (mock, _captured, counter) = spawn_receiver(0, StatusCode::OK).await;
    store
        .upsert_outbound_webhook(&OutboundWebhook {
            id: "out_empty_subscription".to_string(),
            name: "All events".to_string(),
            url: mock.url.clone(),
            enabled: true,
            events: Vec::new(),
            signing_secret: None,
            headers: Default::default(),
            retry_policy: WebhookRetryPolicy::default(),
            created_at: 1,
            updated_at: 1,
        })
        .expect("upsert");

    let runtime = Arc::new(WebhookRuntime::from_store(&store));
    runtime.dispatch_ui_event(
        &store,
        &Client::new(),
        &WsUiEvent::MessageCreated(ChannelMessage {
            message: ChatMessage {
                id: "msg_empty_subscription".to_string(),
                room_id: "room_empty_subscription".to_string(),
                from_peer: "peer".to_string(),
                from_session: None,
                content: "empty subscription".to_string(),
                reply_to: None,
                hop_count: 0,
                attachments: Vec::new(),
                created_at: 1,
                token_usage: None,
            },
            channel_id: flock_core::MAIN_CHANNEL_ID.to_owned(),
        }),
    );
    for _ in 0..40 {
        if counter.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(counter.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn inbound_corrupt_action_and_strategy_fail_before_trigger_side_effects() {
    let (dir, _state, base_url, admin_cred, _peer_cred, hub_task) = start_hub().await;
    let client = Client::new();

    let created: Value = client
        .post(format!("{base_url}/api/webhooks/inbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Corrupt action check",
            "action": "send_message",
            "default_peer_id": "chatgpt"
        }))
        .send()
        .await
        .expect("create inbound")
        .json()
        .await
        .expect("created json");
    let hook_id = created["webhook"]["id"].as_str().expect("id").to_string();
    let token = created["token"].as_str().expect("token").to_string();
    let endpoint = created["webhook"]["endpoint_path"]
        .as_str()
        .expect("endpoint")
        .to_string();

    {
        let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
        conn.execute(
            "UPDATE inbound_webhooks SET action = ?1 WHERE id = ?2",
            params!["unknown_action", hook_id],
        )
        .expect("corrupt action");
    }
    let body = json!({ "content": "must not dispatch" }).to_string();
    let response = client
        .post(format!("{base_url}{endpoint}"))
        .header(WEBHOOK_TOKEN_HEADER, &token)
        .header("Content-Type", "application/json")
        .body(body.clone())
        .send()
        .await
        .expect("trigger corrupt action");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let created_strategy: Value = client
        .post(format!("{base_url}/api/webhooks/inbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Corrupt strategy check",
            "action": "send_message",
            "default_peer_id": "chatgpt"
        }))
        .send()
        .await
        .expect("create strategy inbound")
        .json()
        .await
        .expect("created strategy json");
    let strategy_id = created_strategy["webhook"]["id"]
        .as_str()
        .expect("strategy id")
        .to_string();
    let strategy_token = created_strategy["token"]
        .as_str()
        .expect("strategy token")
        .to_string();
    let strategy_endpoint = created_strategy["webhook"]["endpoint_path"]
        .as_str()
        .expect("strategy endpoint")
        .to_string();
    {
        let conn = Connection::open(dir.path().join("flock.db")).expect("database connection");
        conn.execute(
            "UPDATE inbound_webhooks SET default_session_strategy_json = ?1 WHERE id = ?2",
            params!["{", strategy_id],
        )
        .expect("corrupt strategy");
    }
    let response = client
        .post(format!("{base_url}{strategy_endpoint}"))
        .header(WEBHOOK_TOKEN_HEADER, &strategy_token)
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .expect("trigger corrupt strategy");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    hub_task.abort();
}

#[tokio::test]
async fn inbound_webhook_enforces_auth_hmac_model_override_and_triggers_actions() {
    let (dir, state, base_url, admin_cred, _peer_cred, hub_task) = start_hub().await;
    let client = Client::new();
    let hmac_input = format!("in_hmac_{}", Uuid::new_v4().simple());

    // Create inbound webhook for send_message with HMAC + model override enabled.
    let create_resp = client
        .post(format!("{base_url}/api/webhooks/inbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "CI Message Trigger",
            "enabled": true,
            "signing_secret": hmac_input,
            "action": "send_message",
            "default_peer_id": "chatgpt",
            "default_cwd": dir.path().to_string_lossy(),
            "default_model": "default-model",
            "allow_model_override": true
        }))
        .send()
        .await
        .expect("create inbound");
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: Value = create_resp.json().await.expect("json");
    let hook_id = created["webhook"]["id"].as_str().expect("id").to_string();
    let token = created["token"].as_str().expect("token once").to_string();
    let endpoint = created["webhook"]["endpoint_path"]
        .as_str()
        .expect("endpoint")
        .to_string();
    assert_eq!(endpoint, format!("/webhooks/in/{hook_id}"));
    assert!(created["webhook"].get("token_hash").is_none());
    assert!(created["webhook"].get("signing_secret").is_none());

    let trigger_body = serde_json::to_vec(&json!({
        "content": "Run smoke checks from inbound webhook",
        "model": "override-model"
    }))
    .expect("body");

    // 1. Missing token -> 401
    let no_tok = client
        .post(format!("{base_url}{endpoint}"))
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("no tok");
    assert_eq!(no_tok.status(), StatusCode::UNAUTHORIZED);

    // 2. Wrong token -> 401
    let bad_tok = client
        .post(format!("{base_url}{endpoint}"))
        .header(WEBHOOK_TOKEN_HEADER, "wrong-value")
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("bad tok");
    assert_eq!(bad_tok.status(), StatusCode::UNAUTHORIZED);

    // 3. Valid token but missing HMAC -> 401
    let missing_sig = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&token)
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("missing sig");
    assert_eq!(missing_sig.status(), StatusCode::UNAUTHORIZED);

    // 4. Valid token + invalid HMAC -> 401
    let bad_sig = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&token)
        .header(WEBHOOK_SIGNATURE_HEADER, "sha256=deadbeef")
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("bad sig");
    assert_eq!(bad_sig.status(), StatusCode::UNAUTHORIZED);

    // 5. Valid token + valid HMAC -> enqueues message & honors model override
    let sig = format_signature_header(&hmac_input, &trigger_body);
    let ok_resp = client
        .post(format!("{base_url}{endpoint}"))
        .header(WEBHOOK_TOKEN_HEADER, &token)
        .header(WEBHOOK_SIGNATURE_HEADER, sig)
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("valid trigger");
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let triggered: Value = ok_resp.json().await.expect("json");
    assert_eq!(triggered["ok"], json!(true));
    assert_eq!(triggered["effective_model"], json!("override-model"));
    assert_eq!(triggered["delivery_count"], json!(1));
    let room_id = triggered["room_id"].as_str().expect("room_id");
    let msgs = state.store.list_room_messages(room_id, 10).expect("messages");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "Run smoke checks from inbound webhook");
    assert_eq!(msgs[0].from_peer, format!("webhook:{hook_id}"));
    let deliveries = state
        .store
        .list_deliveries_filtered(None, None, Some(room_id), false, 10)
        .expect("deliveries for room");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].model.as_deref(), Some("override-model"));

    // 5b. Spoofing from_peer ("human", "@HuMaN", or another peer) must be rejected with 403.
    for spoof in ["human", "@HuMaN", "chatgpt"] {
        let spoof_body = serde_json::to_vec(&json!({
            "content": "Attempted spoof",
            "from_peer": spoof
        }))
        .expect("spoof body");
        let spoof_sig = format_signature_header(&hmac_input, &spoof_body);
        let spoof_status = client
            .post(format!("{base_url}{endpoint}"))
            .bearer_auth(&token)
            .header(WEBHOOK_SIGNATURE_HEADER, spoof_sig)
            .header("Content-Type", "application/json")
            .body(spoof_body)
            .send()
            .await
            .expect("spoof request")
            .status();
        assert_eq!(
            spoof_status,
            StatusCode::FORBIDDEN,
            "spoofed from_peer={spoof} must be forbidden"
        );
    }

    // 6. Disable model override -> payload model ignored, default_model kept
    let patch_resp = client
        .patch(format!("{base_url}/api/webhooks/inbound/{hook_id}"))
        .bearer_auth(&admin_cred)
        .json(&json!({ "allow_model_override": false }))
        .send()
        .await
        .expect("patch");
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let sig2 = format_signature_header(&hmac_input, &trigger_body);
    let no_override: Value = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&token)
        .header(WEBHOOK_SIGNATURE_HEADER, sig2)
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("trigger without override")
        .json()
        .await
        .expect("json");
    assert_eq!(no_override["effective_model"], json!("default-model"));
    let no_override_room = no_override["room_id"].as_str().expect("room_id");
    let no_override_deliveries = state
        .store
        .list_deliveries_filtered(None, None, Some(no_override_room), false, 10)
        .expect("deliveries");
    let latest_delivery = no_override_deliveries
        .iter()
        .find(|d| d.message_id == no_override["message_id"].as_str().unwrap())
        .expect("delivery for no_override message");
    assert_eq!(latest_delivery.model.as_deref(), Some("default-model"));

    // 7. Token rotation invalidates old token & accepts new token
    let rotated: Value = client
        .post(format!(
            "{base_url}/api/webhooks/inbound/{hook_id}/rotate-token"
        ))
        .bearer_auth(&admin_cred)
        .send()
        .await
        .expect("rotate")
        .json()
        .await
        .expect("json");
    let new_token = rotated["token"].as_str().expect("new token").to_string();
    assert_ne!(new_token, token);

    let sig3 = format_signature_header(&hmac_input, &trigger_body);
    let old_tok_status = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&token)
        .header(WEBHOOK_SIGNATURE_HEADER, sig3.clone())
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("old tok")
        .status();
    assert_eq!(old_tok_status, StatusCode::UNAUTHORIZED);

    let new_tok_status = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&new_token)
        .header(WEBHOOK_SIGNATURE_HEADER, sig3)
        .header("Content-Type", "application/json")
        .body(trigger_body.clone())
        .send()
        .await
        .expect("new tok")
        .status();
    assert_eq!(new_tok_status, StatusCode::OK);

    // 8. Disabled webhook rejects even valid credentials with 403
    client
        .patch(format!("{base_url}/api/webhooks/inbound/{hook_id}"))
        .bearer_auth(&admin_cred)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .expect("disable");
    let disabled_status = client
        .post(format!("{base_url}{endpoint}"))
        .bearer_auth(&new_token)
        .header("Content-Type", "application/json")
        .body(trigger_body)
        .send()
        .await
        .expect("disabled")
        .status();
    assert_eq!(disabled_status, StatusCode::FORBIDDEN);

    // 9. CreateGoal inbound action (default model, override model, and payload.tasks[].model guard)
    let goal_created: Value = client
        .post(format!("{base_url}/api/webhooks/inbound"))
        .bearer_auth(&admin_cred)
        .json(&json!({
            "name": "Goal Trigger",
            "action": "create_goal",
            "default_peer_id": "chatgpt",
            "default_cwd": dir.path().to_string_lossy(),
            "default_model": "goal-default",
            "allow_model_override": false
        }))
        .send()
        .await
        .expect("create goal hook")
        .json()
        .await
        .expect("json");
    let goal_hook_id = goal_created["webhook"]["id"].as_str().expect("id");
    let goal_hook_endpoint = goal_created["webhook"]["endpoint_path"]
        .as_str()
        .expect("endpoint");
    let goal_tok = goal_created["token"].as_str().expect("token");
    let goal_spoof_status = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Spoofed Goal",
            "description": "Must reject spoofed from_peer",
            "from_peer": "human"
        }))
        .send()
        .await
        .expect("spoofed goal")
        .status();
    assert_eq!(goal_spoof_status, StatusCode::FORBIDDEN);

    // 9a. allow_model_override=false: default task ignores payload.model and uses default_model
    let goal_http = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Inbound Goal Default",
            "description": "Verify goal creation via webhook",
            "model": "ignored-goal-override"
        }))
        .send()
        .await
        .expect("trigger goal");
    let goal_status = goal_http.status();
    let goal_resp: Value = goal_http.json().await.expect("json");
    assert_eq!(goal_status, StatusCode::OK, "goal trigger error: {goal_resp}");
    assert_eq!(goal_resp["ok"], json!(true));
    assert_eq!(goal_resp["effective_model"], json!("goal-default"));
    let goal_id = goal_resp["goal_id"].as_str().expect("goal_id");
    let goal_tasks = state
        .store
        .get_goal_detail(goal_id)
        .expect("goal detail")
        .expect("goal exists")
        .tasks;
    assert_eq!(goal_tasks.len(), 1);
    assert_eq!(goal_tasks[0].model.as_deref(), Some("goal-default"));

    // 9b. allow_model_override=false: payload.tasks[].model must be rejected with 403
    let task_bypass_status = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Bypass Attempt",
            "description": "Task model override must be rejected",
            "tasks": [{
                "key": "t1",
                "title": "Task 1",
                "instruction": "Do work",
                "assignee_peer": "chatgpt",
                "model": "bypass-model"
            }]
        }))
        .send()
        .await
        .expect("task bypass")
        .status();
    assert_eq!(task_bypass_status, StatusCode::FORBIDDEN);

    // 9c. allow_model_override=false: payload.tasks[] without model inherits default_model
    let task_inherit_http = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Inherit Default Goal",
            "description": "Task without model inherits default_model",
            "tasks": [{
                "key": "t1",
                "title": "Task 1",
                "instruction": "Do work",
                "assignee_peer": "chatgpt"
            }]
        }))
        .send()
        .await
        .expect("task inherit");
    assert_eq!(task_inherit_http.status(), StatusCode::OK);
    let task_inherit_resp: Value = task_inherit_http.json().await.expect("json");
    let inherit_goal_id = task_inherit_resp["goal_id"].as_str().expect("goal_id");
    let inherit_tasks = state
        .store
        .get_goal_detail(inherit_goal_id)
        .expect("inherit detail")
        .expect("inherit goal exists")
        .tasks;
    assert_eq!(inherit_tasks[0].model.as_deref(), Some("goal-default"));

    // 9d. Enable allow_model_override: default task uses payload.model; explicit task.model is trimmed & persisted
    let enable_resp = client
        .patch(format!("{base_url}/api/webhooks/inbound/{goal_hook_id}"))
        .bearer_auth(&admin_cred)
        .json(&json!({ "allow_model_override": true }))
        .send()
        .await
        .expect("enable override");
    assert_eq!(enable_resp.status(), StatusCode::OK);

    let override_goal_http = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Inbound Goal Override",
            "description": "Override default task model",
            "model": "goal-override"
        }))
        .send()
        .await
        .expect("override goal");
    assert_eq!(override_goal_http.status(), StatusCode::OK);
    let override_goal_resp: Value = override_goal_http.json().await.expect("json");
    assert_eq!(override_goal_resp["effective_model"], json!("goal-override"));
    let override_goal_id = override_goal_resp["goal_id"].as_str().expect("goal_id");
    let override_tasks = state
        .store
        .get_goal_detail(override_goal_id)
        .expect("override detail")
        .expect("override goal exists")
        .tasks;
    assert_eq!(override_tasks[0].model.as_deref(), Some("goal-override"));

    let task_override_http = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Task Model Override",
            "description": "Explicit per-task model allowed",
            "tasks": [{
                "key": "t1",
                "title": "Task 1",
                "instruction": "Do work",
                "assignee_peer": "chatgpt",
                "model": "  task-override-model  "
            }]
        }))
        .send()
        .await
        .expect("task override");
    assert_eq!(task_override_http.status(), StatusCode::OK);
    let task_override_resp: Value = task_override_http.json().await.expect("json");
    let task_override_goal_id = task_override_resp["goal_id"].as_str().expect("goal_id");
    let task_override_tasks = state
        .store
        .get_goal_detail(task_override_goal_id)
        .expect("task override detail")
        .expect("task override goal exists")
        .tasks;
    assert_eq!(
        task_override_tasks[0].model.as_deref(),
        Some("task-override-model")
    );

    // 9e. Flag-like model on payload.tasks[].model rejected with 400
    let bad_task_model_status = client
        .post(format!("{base_url}{goal_hook_endpoint}"))
        .bearer_auth(goal_tok)
        .json(&json!({
            "title": "Bad Task Model",
            "description": "Reject flag-like model",
            "tasks": [{
                "key": "t1",
                "title": "Task 1",
                "instruction": "Do work",
                "assignee_peer": "chatgpt",
                "model": "--bad-flag"
            }]
        }))
        .send()
        .await
        .expect("bad task model")
        .status();
    assert_eq!(bad_task_model_status, StatusCode::BAD_REQUEST);

    hub_task.abort();
}
