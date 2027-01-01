use flock_core::{ChatMessage, Room, WsUiEvent, now_unix_ms};
use flock_hub::{HubState, build_router};
use flock_store::FlockStore;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
use uuid::Uuid;

struct Hub {
    state: Arc<HubState>,
    client: Client,
    base: String,
    room: Room,
}

impl Hub {
    async fn start() -> Self {
        let state = HubState::with_tokens(
            FlockStore::open_in_memory().unwrap(),
            Some(Uuid::new_v4().to_string()),
            Some(Uuid::new_v4().to_string()),
        );
        let room = state
            .store
            .create_room(None, &["pi".into()], None, None)
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = build_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            state,
            client,
            base,
            room,
        }
    }

    fn request(&self, method: Method, path: &str, peer: Option<&str>) -> RequestBuilder {
        let req = self.client.request(method, format!("{}{path}", self.base));
        if let Some(peer) = peer {
            req.bearer_auth(self.state.auth_token.as_ref().unwrap())
                .header("x-flock-peer", peer)
        } else {
            req.bearer_auth(self.state.admin_token.as_ref().unwrap())
        }
    }

    fn summary(&self, method: Method, peer: Option<&str>) -> RequestBuilder {
        self.request(
            method,
            &format!("/api/v1/rooms/{}/summary", self.room.id),
            peer,
        )
    }

    fn message(&self, room_id: &str) -> String {
        let id = Uuid::new_v4().to_string();
        self.state
            .store
            .insert_message(&ChatMessage {
                id: id.clone(),
                room_id: room_id.into(),
                from_peer: "human".into(),
                from_session: None,
                content: "Decision recorded".into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: now_unix_ms(),
                token_usage: None,
            })
            .unwrap();
        id
    }

    async fn mcp(&self, peer: &str, tool: &str, args: Value) -> Value {
        let post = || {
            self.request(Method::POST, "/mcp", Some(peer))
                .header("Accept", "application/json, text/event-stream")
        };
        let init = post()
            .json(&json!({
                "jsonrpc":"2.0", "id":1, "method":"initialize", "params":{
                    "protocolVersion":"2025-03-26", "capabilities":{},
                    "clientInfo":{"name":"room-summary-tests", "version":"1"}
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let session = init.headers()["mcp-session-id"].clone();
        init.bytes().await.unwrap();
        let call = || post().header("Mcp-Session-Id", session.clone());
        call()
            .json(&json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let body = call()
            .json(&json!({
                "jsonrpc":"2.0", "id":2, "method":"tools/call",
                "params":{"name":tool, "arguments":args}
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        let rpc: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
            body.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
                .find(|item| item["id"] == 2)
                .expect("missing MCP response")
        });
        if let Some(error) = rpc.get("error") {
            return json!({"error":error});
        }
        assert_ne!(rpc["result"]["isError"], true, "{rpc}");
        serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

async fn success(req: RequestBuilder) -> Room {
    req.send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn updated(events: &mut Receiver<WsUiEvent>, room: &Room) {
    let WsUiEvent::RoomUpdated(event) = events.try_recv().unwrap() else {
        panic!("expected RoomUpdated");
    };
    assert_eq!(&event, room);
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn put_get_retry_update_and_clear_return_and_broadcast_the_committed_room() {
    let hub = Hub::start().await;
    let source = hub.message(&hub.room.id);
    let mut events = hub.state.ui_tx.subscribe();
    let input = json!({
        "content":"Release plan", "conclusion":"Ready", "completed":["Build"],
        "open_issues":["Signoff"], "next_steps":["Deploy"], "source_message_id":source,
        "base_rev":0, "idempotency_key":"publish-1", "updated_by":"human", "author":"forged", "rev":50, "updated_at":1
    });
    let put = || hub.summary(Method::PUT, Some("pi-code")).json(&input);
    let first = success(put()).await;
    assert_eq!(first.id, hub.room.id);
    let summary = first.summary.as_ref().unwrap();
    assert_eq!(summary.content, "Release plan");
    assert_eq!(summary.updated_by, "pi");
    assert!(summary.updated_at > 1);
    assert_eq!(summary.rev, 1);
    assert_eq!(summary.conclusion.as_deref(), Some("Ready"));
    assert_eq!(summary.completed, ["Build"]);
    assert_eq!(summary.open_issues, ["Signoff"]);
    assert_eq!(summary.next_steps, ["Deploy"]);
    assert_eq!(summary.source_message_id, Some(source));
    updated(&mut events, &first);

    let get = || {
        hub.request(
            Method::GET,
            &format!("/api/v1/rooms/{}", hub.room.id),
            Some("pi"),
        )
    };
    assert_eq!(success(get()).await, first);
    assert_eq!(success(put()).await, first); // Retry with the original, now stale base_rev.
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

    let second = success(hub.summary(Method::PUT, None).json(&json!({
        "content":"Released", "base_rev":1, "idempotency_key":"   ", "source_message_id":"   ", "updated_by":"pi"
    })))
    .await;
    let summary = second.summary.as_ref().unwrap();
    assert_eq!(summary.updated_by, "human");
    assert_eq!(summary.content, "Released");
    assert_eq!(summary.rev, 2);
    assert_eq!(summary.idempotency_key, None);
    assert_eq!(summary.source_message_id, None);
    assert!(summary.open_issues.is_empty());
    updated(&mut events, &second);

    let cleared = success(
        hub.summary(Method::DELETE, Some("pi"))
            .query(&[("base_rev", 2)]),
    )
    .await;
    assert!(cleared.summary.is_none());
    assert_eq!(cleared.summary_rev, 3);
    assert_eq!(success(get()).await, cleared);
    updated(&mut events, &cleared);
    let recreated = success(hub.summary(Method::PUT, Some("pi")).json(&json!({
        "content":"Next release", "base_rev":3
    })))
    .await;
    assert_eq!(recreated.summary.as_ref().unwrap().rev, 4);
    updated(&mut events, &recreated);
    let deleted = success(hub.summary(Method::DELETE, None)).await;
    assert!(deleted.summary.is_none());
    updated(&mut events, &deleted);
    let empty_again = success(hub.summary(Method::DELETE, None)).await;
    assert_eq!(empty_again, deleted);
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn invalid_source_nonmember_spoof_stale_revision_and_missing_room_have_no_side_effects() {
    let hub = Hub::start().await;
    let original = success(hub.summary(Method::PUT, None).json(&json!({
        "content":"Keep", "idempotency_key":"keep-1"
    })))
    .await;
    let other = hub
        .state
        .store
        .create_room(None, &["pi".into()], None, None)
        .unwrap();
    let foreign = hub.message(&other.id);
    let mut events = hub.state.ui_tx.subscribe();
    let put = |peer| hub.summary(Method::PUT, Some(peer));
    for (req, expected) in [
        (
            put("pi").json(&json!({"content":"   "})),
            StatusCode::BAD_REQUEST,
        ),
        (
            put("pi").json(&json!({"content":"Edit", "source_message_id":foreign})),
            StatusCode::BAD_REQUEST,
        ),
        (
            put("pi").json(&json!({"content":"Edit", "source_message_id":"missing"})),
            StatusCode::BAD_REQUEST,
        ),
        (
            put("grok")
                .json(&json!({"content":"Edit", "updated_by":"pi", "idempotency_key":"keep-1"})),
            StatusCode::FORBIDDEN,
        ),
        (
            hub.summary(Method::DELETE, Some("grok")),
            StatusCode::FORBIDDEN,
        ),
        (
            put("human").json(&json!({"content":"Edit"})),
            StatusCode::FORBIDDEN,
        ),
        (
            put("pi")
                .header("x-flock-peer", "pi")
                .json(&json!({"content":"Edit"})),
            StatusCode::FORBIDDEN,
        ),
        (
            put("pi").json(&json!({"content":"Edit", "base_rev":0})),
            StatusCode::CONFLICT,
        ),
        (
            hub.summary(Method::DELETE, Some("pi"))
                .json(&json!({"base_rev":0})),
            StatusCode::CONFLICT,
        ),
        (
            hub.request(Method::PUT, "/api/v1/rooms/missing/summary", None)
                .json(&json!({"content":"Edit"})),
            StatusCode::NOT_FOUND,
        ),
        (
            hub.request(Method::DELETE, "/api/v1/rooms/missing/summary", None),
            StatusCode::NOT_FOUND,
        ),
        (
            hub.request(Method::GET, "/api/v1/rooms/missing", None),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(req.send().await.unwrap().status(), expected);
        assert_eq!(
            hub.state.store.get_room(&original.id).unwrap().unwrap(),
            original
        );
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    }
}

#[tokio::test]
async fn mcp_shares_authorization_conflicts_and_events_and_send_preserves_summary() {
    let hub = Hub::start().await;
    let room = &hub.room.id;
    let mut events = hub.state.ui_tx.subscribe();
    let tool = "flock_room_summary";
    let set = json!({"operation":"set", "room_id":room, "content":"Pinned",
        "updated_by":"human", "base_rev":0, "idempotency_key":"pin-1"});
    let first = hub.mcp("pi", tool, set.clone()).await;
    assert_eq!(first["summary"]["updated_by"], "pi", "{first}");
    assert_eq!(first["summary"]["rev"], 1);
    updated(&mut events, &serde_json::from_value(first.clone()).unwrap());
    assert_eq!(hub.mcp("pi", tool, set.clone()).await, first);
    let denied = hub.mcp("grok", tool, set).await;
    assert_eq!(denied["error"]["data"]["code"], "permission_denied");
    let stale = hub
        .mcp(
            "pi",
            tool,
            json!({"operation":"clear", "room_id":room, "base_rev":0}),
        )
        .await;
    assert_eq!(stale["error"]["data"]["code"], "conflict");
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

    let sent = hub
        .mcp(
            "pi",
            "flock_send",
            json!({
                "room_id":room, "content":"Ordinary message", "targets":[{"peer_id":"human"}],
                "summary":{"content":"Do not overwrite"}
            }),
        )
        .await;
    assert!(sent["message_id"].is_string(), "{sent}");
    let get = json!({"operation":"get", "room_id":room});
    let current = hub.mcp("pi", tool, get.clone()).await;
    assert_eq!(current["summary"], first["summary"]);
    assert_eq!(current["summary_rev"], 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    while events.try_recv().is_ok() {}
    let cleared = hub
        .mcp(
            "pi",
            tool,
            json!({"operation":"clear", "room_id":room, "base_rev":1}),
        )
        .await;
    assert!(cleared["summary"].is_null());
    assert_eq!(cleared["summary_rev"], 2);
    updated(
        &mut events,
        &serde_json::from_value(cleared.clone()).unwrap(),
    );
    assert_eq!(hub.mcp("pi", tool, get).await, cleared);
}

#[test]
fn legacy_rooms_migrate_and_summary_survives_reopen() {
    let home = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(home.path().join("flock.db")).unwrap().execute_batch(
        "CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
         INSERT INTO rooms VALUES ('old', 'Legacy', 1, 1);"
    ).unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    let room = store.get_room("old").unwrap().unwrap();
    assert!(room.summary.is_none());
    assert_eq!(room.summary_rev, 0);
    let draft = flock_store::RoomSummaryDraft {
        content: "Saved".into(),
        conclusion: None,
        completed: vec![],
        open_issues: vec![],
        next_steps: vec![],
        source_message_id: None,
    };
    let (saved, changed) = store
        .write_room_summary("old", "human", Some(draft), Some(0), None)
        .unwrap();
    assert!(changed);
    drop(store);
    let reopened = FlockStore::open(home.path()).unwrap();
    assert_eq!(reopened.list_rooms().unwrap(), [saved]);
}
