use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, FederationListenMode, Room, ScheduleRunRecord,
    ScheduleRunStatus, ScheduleTrigger, ScheduledTask, SessionStrategy, now_unix_ms,
};
use flock_hub::{HubState, build_router, schedules::spawn_scheduler};
use flock_store::FlockStore;
use futures_util::{StreamExt, future::join_all};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::HashSet, net::SocketAddr, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async, tungstenite::client::IntoClientRequest,
};
use uuid::Uuid;

const SCHEDULES: &str = "/api/v1/schedules";
const TIMEOUT: Duration = Duration::from_secs(10);

struct Hub {
    addr: SocketAddr,
    client: Client,
    state: Arc<HubState>,
    server: JoinHandle<std::io::Result<()>>,
    home: TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[derive(Deserialize)]
struct Execution {
    schedule: ScheduledTask,
    run: ScheduleRunRecord,
}

#[derive(Deserialize)]
struct Detail {
    schedule: ScheduledTask,
    recent_runs: Vec<ScheduleRunRecord>,
}

#[derive(Deserialize)]
struct History {
    room: Room,
    messages: Vec<ChatMessage>,
}

fn task(fields: Value) -> Value {
    let mut body = json!({
        "name": "Room check",
        "prompt": "Report progress",
        "trigger": {"kind":"interval", "every_secs":3600},
        "targets": [{"peer_id":"dsh", "session_strategy":{"kind":"new"}}]
    });
    body.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    body
}

async fn ok<T: DeserializeOwned>(request: RequestBuilder) -> T {
    let response = request.send().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.url().path()
    );
    response.json().await.unwrap()
}

impl Hub {
    async fn start() -> Self {
        let home = tempfile::tempdir().unwrap();
        let state = HubState::with_tokens(
            FlockStore::open(home.path()).unwrap(),
            Some(Uuid::new_v4().to_string()),
            Some(Uuid::new_v4().to_string()),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        // Run the production scheduler. Room readers consume deliveries locally, so
        // no queue worker should launch a CLI or contact an external harness.
        spawn_scheduler(state.clone());
        Self {
            addr,
            client: Client::builder()
                .no_proxy()
                .timeout(TIMEOUT)
                .build()
                .unwrap(),
            state,
            server,
            home,
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("http://{}{path}", self.addr))
    }

    fn admin(&self, method: Method, path: &str) -> RequestBuilder {
        self.request(method, path)
            .bearer_auth(self.state.admin_token.as_ref().unwrap())
    }

    fn peer(&self, method: Method, path: &str) -> RequestBuilder {
        self.request(method, path)
            .bearer_auth(self.state.auth_token.as_ref().unwrap())
    }

    async fn create(&self, fields: Value) -> ScheduledTask {
        ok(self.admin(Method::POST, SCHEDULES).json(&task(fields))).await
    }

    async fn patch(&self, id: &str, fields: Value) -> ScheduledTask {
        ok(self
            .admin(Method::PATCH, &format!("{SCHEDULES}/{id}"))
            .json(&fields))
        .await
    }

    async fn run(&self, id: &str) -> Execution {
        let result: Execution =
            ok(self.admin(Method::POST, &format!("{SCHEDULES}/{id}/run"))).await;
        assert!(result.run.manual);
        assert_eq!(result.run.schedule_id, id);
        assert_eq!(result.schedule.id, id);
        result
    }

    async fn detail(&self, id: &str) -> Detail {
        ok(self.peer(Method::GET, &format!("{SCHEDULES}/{id}"))).await
    }

    async fn deliveries(&self) -> Vec<DeliveryRecord> {
        ok(self.admin(Method::GET, "/api/v1/deliveries")).await
    }

    async fn history(&self, room: &str) -> History {
        ok(self.peer(Method::GET, &format!("/api/v1/rooms/{room}/messages"))).await
    }
}

fn assert_success(run: &ScheduleRunRecord, count: usize) {
    assert_eq!(run.status, ScheduleRunStatus::Succeeded, "{run:?}");
    assert!(run.error.is_none());
    assert_eq!(run.target_count, count);
    assert_eq!(run.dispatched_count, count);
    assert_eq!(run.delivery_ids.len(), count);
    assert!(run.room_id.is_some() && run.message_id.is_some());
}

#[tokio::test]
async fn single_target_resolves_alias_and_fills_blank_workspace() {
    let hub = Hub::start().await;
    let cwd = hub.home.path().to_str().unwrap();
    let created = hub
        .create(json!({
            "targets":[{"peer_id":"@codex","session_strategy":{"kind":"new","cwd":" "}}],
            "default_cwd":cwd
        }))
        .await;
    let Execution { schedule, run } = hub.run(&created.id).await;
    assert_success(&run, 1);
    assert_eq!(schedule.run_count, 1);
    assert_eq!(schedule.room_id, run.room_id);
    let deliveries = hub.deliveries().await;
    assert_eq!(deliveries.len(), created.targets.len());
    let delivery = &deliveries[0];
    assert_eq!(delivery.id, run.delivery_ids[0]);
    assert_eq!(delivery.target_peer, "chatgpt");
    assert_eq!(
        delivery.session_strategy,
        SessionStrategy::New {
            title: None,
            cwd: Some(cwd.into())
        }
    );
    let history = hub.history(&delivery.room_id).await;
    assert_eq!(history.room.members, ["chatgpt"]);
    assert_eq!(history.messages.len(), 1);
    let msg = &history.messages[0];
    assert_eq!(msg.id, delivery.message_id);
    assert_eq!(Some(&msg.id), run.message_id.as_ref());
    assert_eq!(Some(&msg.room_id), run.room_id.as_ref());
    assert_eq!(msg.from_peer, "human");
    assert_eq!(msg.content, created.prompt);
}

#[tokio::test]
async fn reuse_adds_members_and_delivers_to_each_peer_and_distinct_session() {
    let hub = Hub::start().await;
    let task = hub.create(json!({"room_mode":"reuse_bound_room"})).await;
    assert!(task.room_id.is_none());
    let first = hub.run(&task.id).await;
    assert_success(&first.run, 1);
    let room = first.run.room_id.unwrap();
    assert_eq!(
        hub.detail(&task.id).await.schedule.room_id.as_ref(),
        Some(&room)
    );
    assert_eq!(hub.history(&room).await.room.members, ["dsh"]);

    // Anchor each reader at the first publication so it can fetch the next
    // message even if the HTTP request reaches the server after enqueue.
    let cursor = first.run.message_id.unwrap();
    let routes = [
        ("chatgpt", "review", true),
        ("dsh", "plan", false),
        ("chatgpt", "build", false),
    ];
    for (peer, session, _) in routes {
        let native = serde_json::from_value(json!({
            "peer_id": peer,
            "session_id": session,
            "run_state": "idle"
        }))
        .unwrap();
        hub.state.store.upsert_session(&native).unwrap();
    }
    let targets: Vec<_> = routes
        .iter()
        .map(|(peer, session, fallback_to_new)| {
            json!({
                "peer_id":peer,
                "session_strategy":{"kind":"existing","session_id":session,"fallback_to_new":fallback_to_new}
            })
        })
        .collect();
    let edited = hub
        .patch(
            &task.id,
            json!({"targets":targets, "prompt":"Second check"}),
        )
        .await;
    let second = hub.run(&task.id).await;
    assert_success(&second.run, routes.len());
    assert_eq!(second.run.room_id.as_ref(), Some(&room));
    assert_eq!(second.schedule.room_id.as_ref(), Some(&room));
    let history = hub.history(&room).await;
    let mut members = history.room.members;
    members.sort();
    assert_eq!(members, ["chatgpt", "dsh"]);
    assert_eq!(history.messages.len(), 2);
    let message = second.run.message_id.unwrap();
    assert_ne!(message, cursor);
    let deliveries: Vec<_> = hub
        .deliveries()
        .await
        .into_iter()
        .filter(|d| d.message_id == message)
        .collect();
    assert_eq!(deliveries.len(), edited.targets.len());
    assert!(
        deliveries
            .iter()
            .all(|d| d.status == DeliveryStatus::Queued)
    );
    let wait = |peer: &str, session: &str| {
        hub.peer(Method::GET, &format!("/api/v1/rooms/{room}/wait"))
            .query(&[
                ("exclude_peer", peer),
                ("session_id", session),
                ("after_message_id", cursor.as_str()),
                ("timeout_secs", "1"),
            ])
    };
    // The peer token alone cannot claim a member's deliveries or name a different member.
    for request in [
        wait("chatgpt", "review"),
        wait("chatgpt", "review").header("x-flock-peer", "dsh"),
    ] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for d in &deliveries {
            assert_eq!(
                hub.state.store.get_delivery(&d.id).unwrap().as_ref(),
                Some(d)
            );
        }
    }
    let mut claimed = HashSet::new();
    for ((peer, session, fallback_to_new), id) in routes.into_iter().zip(&second.run.delivery_ids) {
        let d = deliveries.iter().find(|d| &d.id == id).unwrap();
        assert_eq!(d.room_id, room);
        assert_eq!(d.target_peer, peer);
        assert_eq!(d.target_session.as_deref(), Some(session));
        assert_eq!(
            d.session_strategy,
            SessionStrategy::Existing {
                session_id: session.into(),
                fallback_to_new
            }
        );
        let inbox: Value = ok(wait(peer, session).header("x-flock-peer", peer)).await;
        assert_eq!(inbox["timed_out"], false, "{peer}/{session}");
        assert_eq!(inbox["channel_id"], "main");
        assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
        assert_eq!(inbox["messages"][0]["message_id"], message);
        assert_eq!(inbox["messages"][0]["content"], edited.prompt);
        assert!(claimed.insert(id.as_str()));
        for original in &deliveries {
            let current = hub.state.store.get_delivery(&original.id).unwrap().unwrap();
            if claimed.contains(original.id.as_str()) {
                assert_eq!(current.status, DeliveryStatus::Delivered);
                assert_eq!(current.target_session, original.target_session);
                assert!(current.delivered_at.is_some());
            } else {
                assert_eq!(
                    current, *original,
                    "wrong recipient acknowledged by {peer}/{session}"
                );
            }
        }
    }
    let all = hub.deliveries().await;
    assert_eq!(all.len(), 1 + routes.len());
    for id in second.run.delivery_ids {
        let d = all.iter().find(|d| d.id == id).unwrap();
        assert_eq!(d.status, DeliveryStatus::Delivered);
    }
    let detail = hub.detail(&task.id).await;
    assert_eq!(detail.schedule, second.schedule);
    assert_eq!(detail.recent_runs.len(), 2);
}

#[tokio::test]
async fn new_room_per_run_keeps_the_previous_binding() {
    let hub = Hub::start().await;
    let task = hub.create(json!({})).await;
    let bound = hub.run(&task.id).await.run.room_id.unwrap();
    let edited = hub
        .patch(&task.id, json!({"room_mode":"new_room_per_run"}))
        .await;
    assert_eq!(edited.room_id.as_ref(), Some(&bound));

    let mut previous = bound.clone();
    for count in [2, 3] {
        let Execution { schedule, run } = hub.run(&task.id).await;
        assert_success(&run, 1);
        let room = run.room_id.as_ref().unwrap();
        assert_ne!(room, &previous);
        assert_ne!(room, &bound);
        assert_eq!(schedule.room_id.as_ref(), Some(&bound));
        assert_eq!(schedule.last_room_id.as_ref(), Some(room));
        assert_eq!(schedule.run_count, count);
        assert_eq!(hub.detail(&task.id).await.schedule, schedule);
        let history = hub.history(room).await;
        assert_eq!(history.messages.len(), 1);
        assert_eq!(Some(&history.messages[0].id), run.message_id.as_ref());
        previous = room.clone();
    }
    assert_eq!(hub.history(&bound).await.messages.len(), 1);
}

#[tokio::test]
async fn reuse_repairs_missing_archived_and_deleted_rooms() {
    let hub = Hub::start().await;
    let task = hub.create(json!({"room_id":"missing"})).await;
    let mut previous = task.room_id.unwrap();
    for count in 1..=3 {
        let Execution { schedule, run } = hub.run(&task.id).await;
        assert_success(&run, 1);
        let room = run.room_id.as_ref().unwrap();
        assert_ne!(room, &previous);
        assert_eq!(schedule.room_id.as_ref(), Some(room));
        assert_eq!(schedule.last_room_id.as_ref(), Some(room));
        let detail = hub.detail(&task.id).await;
        assert_eq!(detail.schedule, schedule);
        assert_eq!(detail.recent_runs.len(), count);
        assert_eq!(detail.recent_runs[0], run);
        let history = hub.history(room).await;
        assert!(!history.room.archived);
        assert_eq!(history.messages.len(), 1);
        assert_eq!(Some(&history.messages[0].id), run.message_id.as_ref());
        let path = format!("/api/v1/rooms/{room}");
        if count == 1 {
            let archived: Room = ok(hub
                .admin(Method::PATCH, &path)
                .json(&json!({"archived":true})))
            .await;
            assert!(archived.archived);
        } else if count == 2 {
            let deleted: Value = ok(hub.admin(Method::DELETE, &path)).await;
            assert_eq!(deleted["deleted"], true);
        }
        previous = room.clone();
    }
}

#[tokio::test]
async fn manual_runs_preserve_enabled_and_disabled_slots() {
    let hub = Hub::start().await;
    let created = hub
        .create(json!({
            "trigger":{"kind":"once","run_at_ms":now_unix_ms()+3_600_000}
        }))
        .await;
    assert!(created.enabled && created.next_run_at.is_some());
    let first = hub.run(&created.id).await;
    assert_success(&first.run, 1);
    assert!(first.schedule.enabled);
    assert_eq!(first.schedule.next_run_at, created.next_run_at);

    let disabled = hub.patch(&created.id, json!({"enabled":false})).await;
    assert!(!disabled.enabled && disabled.next_run_at.is_none());
    let second = hub.run(&created.id).await;
    assert_success(&second.run, 1);
    assert!(!second.schedule.enabled && second.schedule.next_run_at.is_none());
    assert_eq!(second.schedule.run_count, 2);
    let detail = hub.detail(&created.id).await;
    assert_eq!(detail.schedule, second.schedule);
    assert_eq!(detail.recent_runs, [second.run, first.run]);
    assert_eq!(hub.deliveries().await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_manual_runs_serialize_binding_and_history() {
    let hub = Hub::start().await;
    let task = hub.create(json!({})).await;
    // A manual request is an independent execution, even for the same slot.
    // Start with no binding: competing first runs must agree on a single room.
    let mut results = join_all((0..6).map(|_| hub.run(&task.id))).await;
    results.sort_by_key(|result| result.schedule.run_count);
    let room = results[0].run.room_id.as_ref().unwrap();
    let mut messages = HashSet::new();
    let mut deliveries = HashSet::new();
    let mut runs = HashSet::new();
    for (i, Execution { schedule, run }) in results.iter().enumerate() {
        assert_success(run, 1);
        assert_eq!(schedule.run_count, (i + 1) as u64);
        assert_eq!(schedule.next_run_at, task.next_run_at);
        assert_eq!(schedule.room_id.as_ref(), Some(room));
        assert_eq!(run.room_id.as_ref(), Some(room));
        assert_eq!(schedule.last_message_id, run.message_id);
        assert!(messages.insert(run.message_id.as_ref().unwrap().clone()));
        assert!(deliveries.insert(run.delivery_ids[0].clone()));
        assert!(runs.insert(&run.id));
    }
    let detail = hub.detail(&task.id).await;
    assert_eq!(detail.schedule, results.last().unwrap().schedule);
    assert_eq!(
        detail.recent_runs,
        results
            .iter()
            .rev()
            .map(|r| r.run.clone())
            .collect::<Vec<_>>()
    );
    let history = hub.history(room).await;
    assert_eq!(history.messages.len(), results.len());
    assert_eq!(
        messages,
        history.messages.into_iter().map(|m| m.id).collect()
    );
    let actual = hub.deliveries().await;
    assert_eq!(actual.len(), results.len());
    assert_eq!(deliveries, actual.into_iter().map(|d| d.id).collect());
}

#[tokio::test]
async fn partial_run_delivers_only_the_valid_route() {
    let hub = Hub::start().await;
    let task = hub
        .create(json!({"targets":[
            {"peer_id":"missing-peer"}, {"peer_id":"dsh","session_strategy":{"kind":"new"}}
        ]}))
        .await;
    let Execution { schedule, run } = hub.run(&task.id).await;
    assert_eq!(run.status, ScheduleRunStatus::Partial);
    assert_eq!((run.target_count, run.dispatched_count), (2, 1));
    assert!(
        run.error
            .as_deref()
            .unwrap()
            .contains("unknown peer 'missing-peer'")
    );
    assert_eq!(schedule.last_error, run.error);
    assert_eq!(schedule.last_run_status, Some(run.status));
    let deliveries = hub.deliveries().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target_peer, "dsh");
    assert_eq!(run.delivery_ids, [deliveries[0].id.clone()]);
    assert_eq!(run.message_id.as_ref(), Some(&deliveries[0].message_id));
    assert_eq!(hub.detail(&task.id).await.recent_runs, [run]);
}

#[tokio::test]
async fn all_failed_records_each_error_without_publishing() {
    let hub = Hub::start().await;
    let task = hub
        .create(json!({"targets":[{"peer_id":"human"},{"peer_id":"missing-peer"}]}))
        .await;
    let Execution { schedule, run } = hub.run(&task.id).await;
    assert_eq!(run.status, ScheduleRunStatus::Failed);
    assert_eq!((run.target_count, run.dispatched_count), (2, 0));
    assert!(run.room_id.is_none() && run.message_id.is_none() && run.delivery_ids.is_empty());
    let error = run.error.as_deref().unwrap();
    assert!(
        error.contains("invalid schedule target 'human'")
            && error.contains("unknown peer 'missing-peer'")
    );
    assert_eq!(schedule.last_error, run.error);
    assert_eq!(schedule.last_run_status, Some(run.status));
    assert_eq!(schedule.run_count, 1);
    assert!(hub.deliveries().await.is_empty());
    assert!(hub.state.store.list_rooms().unwrap().is_empty());
    assert_eq!(hub.detail(&task.id).await.recent_runs, [run]);
}

async fn expect_status(request: RequestBuilder, status: StatusCode) {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status, "{}", response.url().path());
}

#[tokio::test]
async fn http_invalid_requests_are_bad_requests_and_leave_state_unchanged() {
    let hub = Hub::start().await;
    for fields in [
        json!({"name":" "}),
        json!({"prompt":""}),
        json!({"targets":[]}),
        json!({"targets":[{"peer_id":"dsh","session_strategy":{"kind":"existing","session_id":"  "}}]}),
        json!({"trigger":{"kind":"interval","every_secs":9}}),
        json!({"trigger":{"kind":"cron","expr":"60 9 * * *"}}),
        json!({"trigger":{"kind":"cron","expr":"0 9 * * *","timezone":"+25:00"}}),
    ] {
        expect_status(
            hub.admin(Method::POST, SCHEDULES).json(&task(fields)),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let list: Value = ok(hub.admin(Method::GET, SCHEDULES)).await;
    assert_eq!(list, json!({"schedules":[]}));
    let created = hub.create(json!({})).await;
    let item = format!("{SCHEDULES}/{}", created.id);
    for fields in [
        json!({}),
        json!({"clear_room_id":true,"room_id":"room"}),
        json!({"clear_default_cwd":true,"default_cwd":hub.home.path()}),
    ] {
        expect_status(
            hub.admin(Method::PATCH, &item).json(&fields),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    // Encoded separators survive the client's path normalization.
    for path in [
        format!("{SCHEDULES}/bad%2Fid"),
        format!("{SCHEDULES}/%20"),
        format!("{item}?limit=0"),
        format!("{item}/runs?limit=0"),
    ] {
        expect_status(hub.admin(Method::GET, &path), StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(hub.detail(&created.id).await.schedule, created);
}

impl Hub {
    async fn federation_credential(&self) -> String {
        // Use only the test hub's isolated configuration and loopback listener.
        let _: Value = ok(self
            .admin(Method::PUT, "/api/v1/federation/config")
            .json(&json!({
                "display_name":"Scheduler tests", "enabled":true, "discoverable":false,
                "listen_mode":FederationListenMode::LoopbackOnly, "allow_lan_pairing":false,
                "external_url":null, "allowed_hosts":[], "allow_any_tunnel_host":false,
                "allow_remote_verify_cmd":false
            })))
        .await;
        let issued: Value = ok(self
            .admin(Method::POST, "/api/v1/federation/tokens")
            .json(&json!({"label":"scheduler"})))
        .await;
        let credential = issued["token"].as_str().unwrap().to_owned();
        expect_status(
            self.request(Method::GET, "/api/v1/federation/info")
                .bearer_auth(&credential),
            StatusCode::OK,
        )
        .await;
        credential
    }
}

#[tokio::test]
async fn http_reads_allow_peer_and_admin_but_writes_require_admin() {
    let hub = Hub::start().await;
    let federation = hub.federation_credential().await;
    let created = hub.create(json!({})).await;
    let item = format!("{SCHEDULES}/{}", created.id);
    for path in [
        SCHEDULES.to_owned(),
        item.clone(),
        format!("{item}/runs?limit=1"),
    ] {
        expect_status(hub.admin(Method::GET, &path), StatusCode::OK).await;
        expect_status(hub.peer(Method::GET, &path), StatusCode::OK).await;
        expect_status(
            hub.request(Method::GET, &path).bearer_auth(&federation),
            StatusCode::FORBIDDEN,
        )
        .await;
        expect_status(hub.request(Method::GET, &path), StatusCode::UNAUTHORIZED).await;
    }
    for (method, path, body) in [
        (Method::POST, SCHEDULES.to_owned(), Some(task(json!({})))),
        (Method::PATCH, item.clone(), Some(json!({"enabled":false}))),
        (Method::POST, format!("{item}/run"), None),
        (Method::DELETE, item, None),
    ] {
        for (mut request, expected) in [
            (hub.peer(method.clone(), &path), StatusCode::FORBIDDEN),
            (
                hub.request(method.clone(), &path).bearer_auth(&federation),
                StatusCode::FORBIDDEN,
            ),
            (hub.request(method, &path), StatusCode::UNAUTHORIZED),
        ] {
            if let Some(body) = &body {
                request = request.json(body);
            }
            expect_status(request, expected).await;
        }
    }
    let list: Value = ok(hub.peer(Method::GET, SCHEDULES)).await;
    assert_eq!(list, json!({"schedules":[created]}));
    assert!(hub.deliveries().await.is_empty());
}

struct Ui(WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>);

impl Ui {
    async fn connect(hub: &Hub) -> Self {
        let mut request = format!("ws://{}/ws/ui", hub.addr)
            .into_client_request()
            .unwrap();
        let auth = format!("Bearer {}", hub.state.admin_token.as_ref().unwrap());
        request
            .headers_mut()
            .insert("authorization", auth.parse().unwrap());
        let (socket, _) = timeout(TIMEOUT, connect_async(request))
            .await
            .unwrap()
            .unwrap();
        Self(socket)
    }

    // Ignore unrelated room, delivery and peer traffic, but never skip an
    // out-of-order schedule event while looking for the expected one.
    async fn next(&mut self, expected: &str) -> Value {
        timeout(TIMEOUT, async {
            loop {
                let frame = self.0.next().await.expect("UI stream closed").unwrap();
                if !frame.is_text() {
                    continue;
                }
                let value: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let kind = value["type"].as_str().unwrap();
                if kind.starts_with("schedule_") || matches!(kind, "snapshot" | "sleep_changed") {
                    assert_eq!(kind, expected);
                    return value["payload"].clone();
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {expected}"))
    }
}

#[tokio::test]
async fn http_crud_matches_ui_snapshot_and_ordered_events() {
    let hub = Hub::start().await;
    let cwd = hub.home.path().to_str().unwrap();
    let task = hub
        .create(json!({"room_id":"prior-room","default_cwd":cwd}))
        .await;
    assert_eq!(task.room_id.as_deref(), Some("prior-room"));
    assert_eq!(task.default_cwd.as_deref(), Some(cwd));
    let id = &task.id;
    let item = format!("{SCHEDULES}/{id}");
    let list: Value = ok(hub.admin(Method::GET, SCHEDULES)).await;
    assert_eq!(list, json!({"schedules":[task]}));
    let mut ui = Ui::connect(&hub).await;
    assert_eq!(ui.next("snapshot").await["schedules"], json!([task]));

    let edited = hub
        .patch(
            id,
            json!({
                "name":"Renamed", "prompt":"Check again",
                "clear_room_id":true, "clear_default_cwd":true
            }),
        )
        .await;
    assert_eq!(edited.name, "Renamed");
    assert_eq!(edited.prompt, "Check again");
    assert!(edited.room_id.is_none() && edited.default_cwd.is_none());
    assert_eq!(hub.detail(id).await.schedule, edited);
    assert_eq!(ui.next("schedule_updated").await, json!(edited));
    let mut runs = vec![];
    for _ in 0..2 {
        let Execution { schedule, run } = hub.run(id).await;
        assert_success(&run, 1);
        assert_eq!(ui.next("schedule_updated").await, json!(schedule));
        assert_eq!(ui.next("schedule_run_recorded").await, json!(run));
        runs.insert(0, run);
        let detail: Value = ok(hub.admin(Method::GET, &item)).await;
        assert_eq!(detail, json!({"schedule":schedule,"recent_runs":runs}));
    }
    let page: Value = ok(hub.admin(Method::GET, &format!("{item}/runs?limit=1"))).await;
    assert_eq!(page, json!({"runs":[runs[0]]}));
    let deleted: Value = ok(hub.admin(Method::DELETE, &item)).await;
    assert_eq!(deleted, json!({"deleted":true, "id":id}));
    assert_eq!(ui.next("schedule_deleted").await, json!({"id":id}));
    let list: Value = ok(hub.peer(Method::GET, SCHEDULES)).await;
    assert_eq!(list, json!({"schedules":[]}));
    for path in [item.clone(), format!("{item}/runs")] {
        expect_status(hub.admin(Method::GET, &path), StatusCode::NOT_FOUND).await;
    }
}

impl Hub {
    // The HTTP API intentionally computes a fresh slot. Supplying the creation
    // time to the real store lets us model downtime without changing the clock.
    fn seed(&self, trigger: Value, created_at: i64) -> ScheduledTask {
        let request = serde_json::from_value(task(json!({"trigger":trigger}))).unwrap();
        let schedule = self
            .state
            .store
            .create_schedule(&request, created_at)
            .unwrap();
        self.state.schedule_notify.notify_one();
        schedule
    }
}

impl Ui {
    async fn automatic(&mut self, task: &ScheduledTask) -> Execution {
        let schedule: ScheduledTask =
            serde_json::from_value(self.next("schedule_updated").await).unwrap();
        let run: ScheduleRunRecord =
            serde_json::from_value(self.next("schedule_run_recorded").await).unwrap();
        assert_eq!(schedule.id, task.id);
        assert_eq!(run.schedule_id, task.id);
        assert!(!run.manual);
        assert!(run.triggered_at >= task.next_run_at.unwrap());
        assert_eq!(schedule.last_run_at, Some(run.triggered_at));
        assert_eq!(schedule.last_run_status, Some(run.status));
        Execution { schedule, run }
    }
}

#[tokio::test]
async fn once_fires_on_timer_and_stays_disabled_on_the_next_scan() {
    let hub = Hub::start().await;
    let mut ui = Ui::connect(&hub).await;
    ui.next("snapshot").await;
    let due = now_unix_ms() + 250;
    let once = hub
        .create(json!({"trigger":{"kind":"once", "run_at_ms":due}}))
        .await;
    assert!(once.enabled);
    assert_eq!(once.next_run_at, Some(due));
    assert_eq!(ui.next("schedule_updated").await, json!(once));
    let Execution { schedule, run } = ui.automatic(&once).await;
    assert_success(&run, 1);
    assert!(!schedule.enabled && schedule.next_run_at.is_none());
    assert_eq!(schedule.run_count, 1);

    // Witness another completed scan instead of relying on a negative sleep.
    let next = hub
        .create(json!({"trigger":{"kind":"once", "run_at_ms":1}}))
        .await;
    assert_eq!(ui.next("schedule_updated").await, json!(next));
    let other = ui.automatic(&next).await;
    assert_success(&other.run, 1);
    let detail = hub.detail(&once.id).await;
    assert_eq!(detail.schedule, schedule);
    assert_eq!(detail.recent_runs, [run.clone()]);
    let deliveries = hub.deliveries().await;
    assert_eq!(deliveries.len(), 2);
    assert!(deliveries.iter().any(|d| d.id == run.delivery_ids[0]));
    assert!(deliveries.iter().any(|d| d.id == other.run.delivery_ids[0]));
}

#[tokio::test]
async fn interval_and_cron_skip_missed_slots_without_catching_up() {
    let hub = Hub::start().await;
    let mut ui = Ui::connect(&hub).await;
    ui.next("snapshot").await;
    const HOUR: i64 = 3_600_000;
    let now = now_unix_ms();
    let old = now - 14 * 24 * HOUR;
    let interval = hub.seed(json!({"kind":"interval","every_secs":3600}), old);
    assert_eq!(interval.next_run_at, Some(old + HOUR));
    let first = ui.automatic(&interval).await;
    assert_success(&first.run, 1);
    assert_eq!(
        first.schedule.next_run_at,
        Some(first.run.triggered_at + HOUR)
    );

    // Choose a UTC hour well away from the test to avoid minute-boundary races.
    let next_hour = now / HOUR + 12;
    let expr = format!("0 {} * * *", next_hour % 24);
    let cron = hub.seed(json!({"kind":"cron","expr":expr,"timezone":"UTC"}), old);
    assert!(cron.next_run_at.unwrap() < now - 12 * 24 * HOUR);
    let second = ui.automatic(&cron).await;
    assert_success(&second.run, 1);
    assert_eq!(second.schedule.next_run_at, Some(next_hour * HOUR));
    for Execution { schedule, run } in [first, second] {
        let detail = hub.detail(&schedule.id).await;
        assert_eq!(detail.schedule, schedule);
        assert_eq!(detail.recent_runs, [run]);
        assert_eq!(schedule.run_count, 1);
        assert!(schedule.enabled && schedule.next_run_at.unwrap() > now_unix_ms());
    }
    assert_eq!(hub.deliveries().await.len(), 2);
}

#[tokio::test]
async fn global_pause_skips_delivery_and_consumes_only_the_due_slot() {
    let hub = Hub::start().await;
    let paused: Value = ok(hub.admin(Method::POST, "/api/v1/control/pause")).await;
    assert_eq!(paused["paused"], true);
    let mut ui = Ui::connect(&hub).await;
    assert_eq!(ui.next("snapshot").await["paused"], true);
    for trigger in [
        json!({"kind":"interval","every_secs":3600}),
        json!({"kind":"once","run_at_ms":1}),
    ] {
        let task = hub.seed(trigger, 1);
        let Execution { schedule, run } = ui.automatic(&task).await;
        assert_eq!(run.status, ScheduleRunStatus::SkippedPaused);
        assert_eq!(run.target_count, 1);
        assert_eq!(run.dispatched_count, 0);
        assert!(run.message_id.is_none() && run.room_id.is_none() && run.delivery_ids.is_empty());
        assert!(run.error.as_deref().unwrap().contains("paused"));
        assert_eq!(schedule.run_count, 0);
        if matches!(task.trigger, ScheduleTrigger::Once { .. }) {
            assert!(!schedule.enabled && schedule.next_run_at.is_none());
        } else {
            assert!(schedule.enabled && schedule.next_run_at.unwrap() > now_unix_ms());
            assert_eq!(schedule.next_run_at, Some(run.triggered_at + 3_600_000));
        }
        let detail = hub.detail(&task.id).await;
        assert_eq!(detail.schedule, schedule);
        assert_eq!(detail.recent_runs, [run]);
    }
    assert!(hub.deliveries().await.is_empty());
    assert!(hub.state.store.list_rooms().unwrap().is_empty());
}

#[tokio::test]
async fn scheduler_wakes_sleeping_hub_without_an_active_http_request() {
    let hub = Hub::start().await;
    let mut ui = Ui::connect(&hub).await;
    ui.next("snapshot").await;
    hub.state.enter_sleep(true).await.unwrap();
    assert!(hub.state.is_sleeping());
    assert_eq!(ui.next("sleep_changed").await["sleeping"], true);

    // HTTP would wake the hub through activity_and_wake_middleware. Insert
    // directly while asleep and observe only the existing socket until dispatch.
    let now = now_unix_ms();
    let once = hub.seed(json!({"kind":"once", "run_at_ms":now + 250}), now);
    assert!(hub.state.is_sleeping());
    assert_eq!(ui.next("sleep_changed").await["sleeping"], false);
    let result = ui.automatic(&once).await;
    assert!(!hub.state.is_sleeping());
    assert_success(&result.run, 1);
    let deliveries = hub.deliveries().await;
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].id, result.run.delivery_ids[0]);
    assert_eq!(hub.detail(&once.id).await.recent_runs, [result.run]);
}

struct Mcp {
    post: RequestBuilder,
    id: u64,
}

// The hub serves JSON-RPC over SSE. Read up to the reply, without waiting for
// the stream to close or assuming a network chunk contains a whole event.
async fn rpc_reply(mut response: reqwest::Response, id: u64) -> Result<Value, Value> {
    assert_eq!(response.status(), StatusCode::OK);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        bytes.extend_from_slice(&chunk);
        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            let line: Vec<_> = bytes.drain(..=end).collect();
            let Some(data) = std::str::from_utf8(&line).unwrap().strip_prefix("data:") else {
                continue;
            };
            if data.trim().is_empty() {
                continue;
            }
            let reply: Value = serde_json::from_str(data).unwrap();
            if reply.get("id").is_none() {
                continue;
            }
            assert_eq!(reply["jsonrpc"], "2.0");
            assert_eq!(reply["id"], id);
            if let Some(error) = reply.get("error") {
                assert!(reply.get("result").is_none());
                return Err(error.clone());
            }
            return Ok(reply.get("result").expect("missing RPC result").clone());
        }
    }
    panic!("MCP stream ended before response {id}");
}

fn tool_call(id: u64, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":"tools/call",
           "params":{"name":"flock_schedule","arguments":arguments}})
}

impl Mcp {
    async fn connect(post: RequestBuilder) -> Self {
        let post = post.header("accept", "application/json, text/event-stream");
        let response = post
            .try_clone()
            .unwrap()
            .json(&json!({
                "jsonrpc":"2.0", "id":1, "method":"initialize",
                "params":{"protocolVersion":"2025-06-18","capabilities":{},
                          "clientInfo":{"name":"schedule-tests","version":"1"}}
            }))
            .send()
            .await
            .unwrap();
        let session = response.headers().get("mcp-session-id").unwrap().clone();
        let init = rpc_reply(response, 1).await.unwrap();
        let post = post.header("mcp-session-id", session).header(
            "mcp-protocol-version",
            init["protocolVersion"].as_str().unwrap(),
        );
        expect_status(
            post.try_clone().unwrap().json(&json!({
                "jsonrpc":"2.0", "method":"notifications/initialized"
            })),
            StatusCode::ACCEPTED,
        )
        .await;
        Self { post, id: 1 }
    }

    async fn call_result(&mut self, arguments: Value) -> Result<Value, Value> {
        self.id += 1;
        let response = self
            .post
            .try_clone()
            .unwrap()
            .json(&tool_call(self.id, arguments))
            .send()
            .await
            .unwrap();
        rpc_reply(response, self.id).await
    }

    async fn call(&mut self, arguments: Value) -> Value {
        let result = self.call_result(arguments).await.unwrap();
        assert_ne!(result["isError"], true, "tool error for RPC {}", self.id);
        assert_eq!(result["content"][0]["type"], "text");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

#[tokio::test]
async fn mcp_schedule_lifecycle_for_peer_and_admin_rejects_federation() {
    let hub = Hub::start().await;
    let federation = hub.federation_credential().await;
    let list = json!({"operation":"list"});
    let anonymous = hub
        .request(Method::POST, "/mcp")
        .json(&tool_call(1, list.clone()));
    expect_status(anonymous, StatusCode::UNAUTHORIZED).await;
    // The production HTTP gate rejects federation before MCP session handling.
    let denied = hub
        .request(Method::POST, "/mcp")
        .bearer_auth(federation)
        .json(&tool_call(1, list.clone()));
    expect_status(denied, StatusCode::FORBIDDEN).await;

    let mut peer = Mcp::connect(hub.peer(Method::POST, "/mcp")).await;
    let mut mcp = Mcp::connect(hub.admin(Method::POST, "/mcp")).await;
    // The hub maps schedule validation failures to JSON-RPC InvalidParams.
    let invalid = mcp
        .call_result(task(json!({
            "operation":"create","trigger":{"kind":"interval","every_secs":1}
        })))
        .await
        .unwrap_err();
    assert_eq!(invalid["code"], -32602);
    assert_eq!(invalid["data"]["code"], "invalid_request");
    assert_eq!(
        invalid["message"],
        "schedule interval must be at least 10 seconds"
    );
    assert_eq!(mcp.call(list.clone()).await, json!({"schedules":[]}));
    let created = mcp.call(task(json!({"operation":"create"}))).await;
    let id = created["id"].as_str().unwrap();
    assert_eq!(mcp.call(list.clone()).await, json!({"schedules":[created]}));
    let updated = mcp
        .call(json!({
            "operation":"update","id":id,"prompt":"MCP progress","enabled":false
        }))
        .await;
    assert_eq!(updated["prompt"], "MCP progress");
    assert_eq!(updated["enabled"], false);
    let result = mcp.call(json!({"operation":"run_now","id":id})).await;
    let run = &result["run"];
    assert_eq!(run["schedule_id"], id);
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["manual"], true);
    assert_eq!(run["dispatched_count"], 1);
    assert_eq!(result["schedule"]["enabled"], false);
    assert_eq!(result["schedule"]["run_count"], 1);
    let detail = mcp.call(json!({"operation":"get","id":id})).await;
    assert_eq!(
        detail,
        json!({"schedule":result["schedule"],"recent_runs":[run]})
    );
    let runs = mcp
        .call(json!({"operation":"runs","id":id,"limit":1}))
        .await;
    assert_eq!(runs, json!({"runs":[run]}));
    assert_eq!(
        peer.call(list.clone()).await,
        json!({"schedules":[result["schedule"]]})
    );
    assert_eq!(peer.call(json!({"operation":"get","id":id})).await, detail);
    assert_eq!(peer.call(json!({"operation":"runs","id":id})).await, runs);
    let rest = hub.detail(id).await;
    assert_eq!(json!(rest.schedule), result["schedule"]);
    assert_eq!(json!(rest.recent_runs), runs["runs"]);
    let deleted = mcp.call(json!({"operation":"delete","id":id})).await;
    assert_eq!(deleted, json!({"deleted":true,"id":id}));
    assert_eq!(mcp.call(list.clone()).await, json!({"schedules":[]}));
    assert_eq!(hub.deliveries().await.len(), 1);
}
