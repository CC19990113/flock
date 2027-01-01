use flock_core::{ChatMessage, Room, WsUiEvent, now_unix_ms};
use flock_hub::{HubState, auth::AuthRole, build_router};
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

    fn request_as(
        &self,
        method: Method,
        path: &str,
        role: AuthRole,
        peer_headers: &[&[u8]],
    ) -> RequestBuilder {
        let token = match role {
            AuthRole::Admin => &self.state.admin_token,
            AuthRole::Peer => &self.state.auth_token,
            AuthRole::Federation => unreachable!(),
        };
        let mut req = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token.as_ref().unwrap());
        for &value in peer_headers {
            req = req.header("x-flock-peer", value);
        }
        req
    }

    fn request(&self, method: Method, path: &str, peer: Option<&str>) -> RequestBuilder {
        match peer {
            Some(peer) => self.request_as(method, path, AuthRole::Peer, &[peer.as_bytes()]),
            None => self.request_as(method, path, AuthRole::Admin, &[]),
        }
    }

    fn summary(&self, method: Method, peer: Option<&str>) -> RequestBuilder {
        self.request(
            method,
            &format!("/api/v1/rooms/{}/summary", self.room.id),
            peer,
        )
    }

    // RoomUpdated is sent synchronously before a successful write returns. Other events,
    // notably CommandLogged, can arrive asynchronously and do not count as room changes.
    fn assert_room(&self, events: &mut Receiver<WsUiEvent>, expected: &Room, changed: bool) {
        let mut updates = Vec::new();
        let mut kinds = Vec::new();
        loop {
            match events.try_recv() {
                Ok(event) => {
                    let value = serde_json::to_value(&event).unwrap();
                    kinds.push(value["type"].as_str().unwrap().to_owned());
                    if let WsUiEvent::RoomUpdated(room) = event
                        && room.id == expected.id
                    {
                        updates.push(room);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(err) => panic!("UI receiver failed: {err}; event types: {kinds:?}"),
            }
        }
        let expected_updates = if changed {
            std::slice::from_ref(expected)
        } else {
            &[]
        };
        assert_eq!(updates, expected_updates, "event types: {kinds:?}");
        assert_eq!(
            &self.state.store.get_room(&expected.id).unwrap().unwrap(),
            expected,
            "persisted room differs; event types: {kinds:?}"
        );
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
        self.mcp_as(AuthRole::Peer, &[peer.as_bytes()], tool, args)
            .await
    }

    async fn mcp_as(
        &self,
        role: AuthRole,
        peer_headers: &[&[u8]],
        tool: &str,
        args: Value,
    ) -> Value {
        let post = || {
            self.request_as(Method::POST, "/mcp", role, peer_headers)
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

#[tokio::test]
async fn put_get_retry_update_and_clear_return_and_broadcast_the_committed_room() {
    let hub = Hub::start().await;
    let source = hub.message(&hub.room.id);
    let mut events = hub.state.ui_tx.subscribe();
    let input = json!({
        "content":"Release plan", "conclusion":"Ready", "completed":["Build"],
        "open_issues":["Signoff"], "next_steps":["Deploy"], "source_message_id":source,
        "base_rev":0, "idempotency_key":"same-key", "updated_by":"human", "author":"forged", "rev":50, "updated_at":1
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
    hub.assert_room(&mut events, &first, true);

    let get = || {
        hub.request(
            Method::GET,
            &format!("/api/v1/rooms/{}", hub.room.id),
            Some("pi"),
        )
    };
    assert_eq!(success(get()).await, first);
    assert_eq!(success(put()).await, first); // Retry with the original, now stale base_rev.
    hub.assert_room(&mut events, &first, false);

    // Reusing the current set key for a clear still requires the right revision.
    let clear = |rev: &str| {
        hub.summary(Method::DELETE, Some("pi"))
            .query(&[("base_rev", rev), ("idempotency_key", "same-key")])
    };
    assert_eq!(
        clear("0").send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    hub.assert_room(&mut events, &first, false);
    let cleared = success(clear("1")).await;
    assert!(cleared.summary.is_none());
    assert_eq!(cleared.summary_rev, 2);
    hub.assert_room(&mut events, &cleared, true);
    assert_eq!(success(clear("1")).await, cleared);
    assert_eq!(success(get()).await, cleared);
    hub.assert_room(&mut events, &cleared, false);

    // A set with that same key is not a replay of the clear, either.
    assert_eq!(put().send().await.unwrap().status(), StatusCode::CONFLICT);
    hub.assert_room(&mut events, &cleared, false);
    let recreated = success(hub.summary(Method::PUT, Some("pi")).json(&json!({
        "content":"Next release", "base_rev":2, "idempotency_key":"same-key"
    })))
    .await;
    assert_eq!(recreated.summary.as_ref().unwrap().rev, 3);
    hub.assert_room(&mut events, &recreated, true);

    let second = success(hub.summary(Method::PUT, None).json(&json!({
        "content":"Released", "base_rev":3, "idempotency_key":"   ", "source_message_id":"   ", "updated_by":"pi"
    })))
    .await;
    let summary = second.summary.as_ref().unwrap();
    assert_eq!(summary.updated_by, "human");
    assert_eq!(summary.content, "Released");
    assert_eq!(summary.rev, 4);
    assert_eq!(summary.idempotency_key, None);
    assert_eq!(summary.source_message_id, None);
    assert!(summary.open_issues.is_empty());
    hub.assert_room(&mut events, &second, true);

    let deleted = success(hub.summary(Method::DELETE, None)).await;
    assert!(deleted.summary.is_none());
    assert_eq!(deleted.summary_rev, 5);
    hub.assert_room(&mut events, &deleted, true);
    let empty_again = success(hub.summary(Method::DELETE, None)).await;
    assert_eq!(empty_again.summary_rev, 6);
    hub.assert_room(&mut events, &empty_again, true);
    let fenced = hub
        .summary(Method::DELETE, None)
        .query(&[("expected_authority_epoch", 1)]);
    assert_eq!(fenced.send().await.unwrap().status(), StatusCode::CONFLICT);
    hub.assert_room(&mut events, &empty_again, false);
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
        hub.assert_room(&mut events, &original, false);
    }
}

#[tokio::test]
async fn http_and_mcp_reject_invalid_peer_headers_for_admin_and_peer() {
    let hub = Hub::start().await;
    let mut events = hub.state.ui_tx.subscribe();
    let tool = "flock_room_summary";
    let set = json!({"operation":"set", "room_id":hub.room.id, "content":"Keep"});
    let result = hub.mcp_as(AuthRole::Admin, &[], tool, set).await;
    assert_eq!(result["summary"]["updated_by"], "human", "{result}");
    let original: Room = serde_json::from_value(result).unwrap();
    hub.assert_room(&mut events, &original, true);
    let room_path = format!("/api/v1/rooms/{}", hub.room.id);
    let summary_path = format!("{room_path}/summary");
    let cases: &[(&str, &[&[u8]])] = &[
        ("duplicate", &[b"pi", b"pi"]),
        ("blank", &[b"   "]),
        ("comma-combined", &[b"pi,pi"]),
        ("non-ASCII bytes", &[b"\xff"]),
        ("absent", &[]),
    ];
    for role in [AuthRole::Admin, AuthRole::Peer] {
        for &(case, headers) in cases {
            if !headers.is_empty() {
                // A tagged request must be rejected before the logger reads the body or
                // dispatches to the JSON extractor (which would reject this bodyless PUT).
                let tagged = hub
                    .request_as(Method::PUT, &summary_path, role, headers)
                    .header("x-flock-tool", tool)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    tagged.status(),
                    StatusCode::FORBIDDEN,
                    "tagged {role:?} {case}"
                );
                hub.assert_room(&mut events, &original, false);
            }
            for (method, path, operation) in [
                (Method::PUT, &summary_path, "set"),
                (Method::DELETE, &summary_path, "clear"),
                (Method::GET, &room_path, "get"),
            ] {
                if headers.is_empty() && (role == AuthRole::Admin || method == Method::GET) {
                    continue;
                }
                let mut req = hub.request_as(method.clone(), path, role, headers);
                let mut args = json!({"operation": operation, "room_id": hub.room.id});
                if method == Method::PUT {
                    req = req.json(&json!({"content":"Overwrite"}));
                    args["content"] = json!("Overwrite");
                }
                assert_eq!(
                    req.send().await.unwrap().status(),
                    StatusCode::FORBIDDEN,
                    "HTTP {role:?} {case} {method}"
                );
                hub.assert_room(&mut events, &original, false);
                let result = hub.mcp_as(role, headers, tool, args).await;
                assert_eq!(
                    result["error"]["data"]["code"], "permission_denied",
                    "MCP {role:?} {case} {operation}: {result}"
                );
                hub.assert_room(&mut events, &original, false);
            }
        }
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
    let pinned: Room = serde_json::from_value(first.clone()).unwrap();
    hub.assert_room(&mut events, &pinned, true);
    assert_eq!(hub.mcp("pi", tool, set.clone()).await, first);
    hub.assert_room(&mut events, &pinned, false);
    let denied = hub.mcp("grok", tool, set).await;
    assert_eq!(denied["error"]["data"]["code"], "permission_denied");
    hub.assert_room(&mut events, &pinned, false);
    let clear = |rev| {
        json!({
            "operation":"clear", "room_id":room, "base_rev":rev, "idempotency_key":"pin-1"
        })
    };
    let stale = hub.mcp("pi", tool, clear(0)).await;
    assert_eq!(stale["error"]["data"]["code"], "conflict");
    hub.assert_room(&mut events, &pinned, false);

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
    hub.assert_room(
        &mut events,
        &serde_json::from_value(current).unwrap(),
        false,
    );
    let cleared = hub.mcp("pi", tool, clear(1)).await;
    assert!(cleared["summary"].is_null());
    assert_eq!(cleared["summary_rev"], 2);
    let empty: Room = serde_json::from_value(cleared.clone()).unwrap();
    hub.assert_room(&mut events, &empty, true);
    assert_eq!(hub.mcp("pi", tool, clear(1)).await, cleared);
    assert_eq!(hub.mcp("pi", tool, get).await, cleared);
    hub.assert_room(&mut events, &empty, false);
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

#[test]
fn existing_set_keys_migrate_and_clear_retries_survive_reopen() {
    let home = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(home.path().join("flock.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE rooms (id TEXT PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL,
         updated_at INTEGER NOT NULL, summary_json TEXT, summary_rev INTEGER NOT NULL DEFAULT 0);",
    )
    .unwrap();
    let summary = json!({"content":"Existing", "rev":1, "updated_by":"human",
                         "updated_at":2, "idempotency_key":"shared"});
    db.execute(
        "INSERT INTO rooms VALUES ('old', 'Legacy', 1, 2, ?1, 1)",
        [summary.to_string()],
    )
    .unwrap();
    drop(db);
    let store = FlockStore::open(home.path()).unwrap();
    let existing = store.get_room("old").unwrap().unwrap();
    let draft = flock_store::RoomSummaryDraft {
        content: "Existing".into(),
        conclusion: None,
        completed: vec![],
        open_issues: vec![],
        next_steps: vec![],
        source_message_id: None,
    };
    let key = || Some("shared".to_owned());
    let replay = store
        .write_room_summary("old", "human", Some(draft), Some(0), key())
        .unwrap();
    assert_eq!(replay, (existing, false));
    let (cleared, changed) = store
        .write_room_summary("old", "human", None, Some(1), key())
        .unwrap();
    assert!(changed && cleared.summary.is_none());
    assert_eq!(cleared.summary_rev, 2);
    drop(store);

    let reopened = FlockStore::open(home.path()).unwrap();
    assert!(matches!(
        reopened.write_room_summary("old", "human", None, Some(1), Some("other".into())),
        Err(flock_core::FlockError::Conflict(_))
    ));
    let retry = reopened
        .write_room_summary("old", "human", None, Some(1), key())
        .unwrap();
    assert_eq!(retry, (cleared.clone(), false));
    assert_eq!(reopened.get_room("old").unwrap().unwrap(), cleared);
}
