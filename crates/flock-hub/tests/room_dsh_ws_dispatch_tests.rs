//! Both DSH transports must bind a newly created session before injection.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, HarnessKind, PeerEndpoint, PeerPermissions,
    PeerProfile, RunState, SessionRef, WsAdapterMessage,
};
use flock_hub::{HubState, queue::run_queue_tick, ws::ws_adapter_handler};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::Arc;
use tokio::time::{Duration, sleep, timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

fn ws_hub() -> Arc<HubState> {
    let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
    Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
    state
}

async fn connect_dsh(
    state: &Arc<HubState>,
) -> (
    WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    tokio::task::JoinHandle<()>,
) {
    let store = &state.store;
    store
        .upsert_peer(&PeerProfile {
            id: "dsh".into(),
            display_name: "DSH".into(),
            aliases: vec![],
            capabilities: vec![],
            description: String::new(),
            endpoint: PeerEndpoint::Local,
            harness_kind: HarnessKind::DshDesktop,
            permissions: PeerPermissions {
                allow_new_session: true,
                debounce_ms: 0,
                ..Default::default()
            },
        })
        .unwrap();
    store.ensure_room(Some("room"), None).unwrap();
    store.set_room_members("room", &["dsh".into()]).unwrap();
    let msg: ChatMessage = serde_json::from_value(json!({
        "room_id":"room", "id":"ask", "from_peer":"human", "content":"Review", "created_at":42
    }))
    .unwrap();
    let delivery: DeliveryRecord = serde_json::from_value(json!({
        "room_id":"room", "id":"del-ask", "message_id":"ask", "from_peer":"human",
        "target_peer":"dsh", "created_at":42, "updated_at":42, "status":"queued",
        "session_strategy":{"kind":"new", "cwd":"/work/explicit"}
    }))
    .unwrap();
    store
        .publish_room_request(
            &msg,
            Some("main"),
            None,
            "Main",
            "node",
            &[delivery],
            None,
            &Default::default(),
        )
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/ws/adapter/{peer_id}",
            axum::routing::get(ws_adapter_handler),
        )
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (socket, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    timeout(Duration::from_secs(8), async {
        while state.ws_bus.get_handle("dsh").await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (socket, server)
}

#[tokio::test]
async fn test_dsh_new_session_completion_before_ack_preserves_session_and_original_request() {
    let state = ws_hub();
    let (mut socket, server) = connect_dsh(&state).await;
    timeout(Duration::from_secs(8), async {
        let tick = async {
            loop {
                run_queue_tick(&state).await.unwrap();
                let d = state.store.get_delivery("del-ask").unwrap().unwrap();
                if d.status.is_terminal() {
                    assert_eq!(d.status, DeliveryStatus::Delivered, "{d:?}");
                    assert_eq!(d.target_session.as_deref(), Some("native"));
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        };
        let adapter = async {
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                let frame: WsAdapterMessage =
                    serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let response = match frame {
                    WsAdapterMessage::Ping { ts } => WsAdapterMessage::Pong { ts },
                    WsAdapterMessage::RpcRequest { id, method, params } => {
                        let result = match method.as_str() {
                            "create_session" => {
                                assert_eq!(params["cwd"], "/work/explicit");
                                json!({"session_id":"native","workspace_path":"/work/explicit/"})
                            }
                            "inject_prompt" => {
                                assert_eq!(params["session_id"], "native");
                                let claim = state.store.get_delivery("del-ask").unwrap().unwrap();
                                assert_eq!(claim.status, DeliveryStatus::Dispatched);
                                assert_eq!(claim.target_session.as_deref(), Some("native"));
                                let mut completion =
                                    serde_json::to_value(WsAdapterMessage::TurnCompleted {
                                        peer_id: "dsh".into(),
                                        session_id: "native".into(),
                                        room_id: Some("room".into()),
                                        content: "Early reply".into(),
                                    })
                                    .unwrap();
                                completion["message_id"] = params["message_id"].clone();
                                completion["request_id"] = params["request_id"].clone();
                                socket
                                    .send(Message::Text(completion.to_string().into()))
                                    .await
                                    .unwrap();
                                while state.store.list_room_messages("room", 5).unwrap().len() < 2 {
                                    sleep(Duration::from_millis(5)).await;
                                }
                                let ack = WsAdapterMessage::RpcResponse {
                                    id,
                                    ok: true,
                                    result: Some(json!({})),
                                    error: None,
                                };
                                socket
                                    .send(Message::Text(
                                        serde_json::to_string(&ack).unwrap().into(),
                                    ))
                                    .await
                                    .unwrap();
                                break;
                            }
                            _ => panic!("unexpected RPC {method}"),
                        };
                        WsAdapterMessage::RpcResponse {
                            id,
                            ok: true,
                            result: Some(result),
                            error: None,
                        }
                    }
                    other => panic!("unexpected frame {other:?}"),
                };
                socket
                    .send(Message::Text(
                        serde_json::to_string(&response).unwrap().into(),
                    ))
                    .await
                    .unwrap();
            }
        };
        tokio::join!(tick, adapter);
    })
    .await
    .unwrap();
    let session = state.store.get_session("dsh", "native").unwrap().unwrap();
    assert_eq!(session.run_state, RunState::Idle);
    assert_eq!(session.workspace_path.as_deref(), Some("/work/explicit/"));
    let messages = state.store.list_room_messages("room", 5).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].reply_to.as_deref(), Some("ask"));
    assert_eq!(messages[1].from_session.as_deref(), Some("native"));
    assert_eq!(messages[1].content, "Early reply");
    assert_eq!(
        state
            .store
            .room_request("room", &messages[1].id)
            .unwrap()
            .unwrap()
            .turn_id
            .as_deref(),
        Some("del-ask")
    );
    socket.close(None).await.unwrap();
    server.abort();
}

#[derive(Clone, Copy)]
enum CreationConflict {
    History,
    Stream,
    Workspace,
}

async fn reject_foreign_session(state: Arc<HubState>, conflict: CreationConflict) {
    let (mut socket, server) = connect_dsh(&state).await;
    state.store.ensure_room(Some("other"), None).unwrap();
    let original: SessionRef = serde_json::from_value(json!({
        "peer_id":"dsh", "session_id":"native", "workspace_path":"/work/other",
        "run_state":"busy", "busy_since":10, "updated_at":10
    }))
    .unwrap();
    if !matches!(conflict, CreationConflict::Workspace) {
        state.store.upsert_session(&original).unwrap();
    }
    if matches!(conflict, CreationConflict::Stream) {
        state.record_active_room_peer_session("other", "dsh", "native");
    } else if matches!(conflict, CreationConflict::History) {
        let previous: ChatMessage = serde_json::from_value(json!({
            "room_id":"other", "id":"prior", "from_peer":"dsh", "from_session":"native",
            "content":"Previous reply", "created_at":10
        }))
        .unwrap();
        state.store.insert_message(&previous).unwrap();
    }
    let mut created = false;
    timeout(Duration::from_secs(8), async {
        loop {
            run_queue_tick(&state).await.unwrap();
            let delivery = state.store.get_delivery("del-ask").unwrap().unwrap();
            if delivery.status.is_terminal() {
                assert!(created, "{delivery:?}");
                assert_eq!(delivery.status, DeliveryStatus::Failed, "{delivery:?}");
                assert_ne!(delivery.target_session.as_deref(), Some("native"));
                let expected = match conflict {
                    CreationConflict::Workspace => "different workspace",
                    _ => "unavailable",
                };
                assert!(
                    delivery
                        .last_error
                        .as_deref()
                        .is_some_and(|e| e.contains("create_session") && e.contains(expected)),
                    "{delivery:?}"
                );
                break;
            }
            let frame = tokio::select! {
                frame = socket.next() => frame.unwrap().unwrap(),
                _ = sleep(Duration::from_millis(5)) => continue,
            };
            let response = match serde_json::from_str(frame.to_text().unwrap()).unwrap() {
                WsAdapterMessage::Ping { ts } => WsAdapterMessage::Pong { ts },
                WsAdapterMessage::RpcRequest { id, method, .. } => {
                    let result = match method.as_str() {
                        "list_sessions" => json!([]),
                        "create_session" => {
                            assert!(!created);
                            created = true;
                            match conflict {
                                CreationConflict::Workspace => json!({"session_id":"native", "workspace_path":"/work/wrong"}),
                                _ => json!({"session_id":"native", "workspace_path":"/work/explicit"}),
                            }
                        }
                        "inject_prompt" => panic!("injected into an invalid session or workspace"),
                        _ => panic!("unexpected RPC {method}"),
                    };
                    WsAdapterMessage::RpcResponse {
                        id,
                        ok: true,
                        result: Some(result),
                        error: None,
                    }
                }
                other => panic!("unexpected frame {other:?}"),
            };
            socket
                .send(Message::Text(
                    serde_json::to_string(&response).unwrap().into(),
                ))
                .await
                .unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        state.store.get_session("dsh", "native").unwrap(),
        (!matches!(conflict, CreationConflict::Workspace)).then_some(original)
    );
    assert_eq!(state.latest_active_room_peer_session("room", "dsh"), None);
    socket.close(None).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn test_dsh_ws_create_session_rejects_another_rooms_session() {
    reject_foreign_session(ws_hub(), CreationConflict::History).await;
    reject_foreign_session(ws_hub(), CreationConflict::Stream).await;
}

#[tokio::test]
async fn t05_dsh_never_injects_into_an_unexpected_workspace() {
    reject_foreign_session(ws_hub(), CreationConflict::Workspace).await;
    #[cfg(feature = "bundled-adapters")]
    reject_foreign_session(
        HubState::new(FlockStore::open_in_memory().unwrap()),
        CreationConflict::Workspace,
    )
    .await;
}

#[cfg(feature = "bundled-adapters")]
#[tokio::test]
async fn test_dsh_bundled_create_session_rejects_another_rooms_session() {
    for conflict in [CreationConflict::History, CreationConflict::Stream] {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        assert!(state.runtime_adapter(HarnessKind::DshDesktop).is_some());
        reject_foreign_session(state, conflict).await;
    }
}

#[cfg(not(feature = "bundled-adapters"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a local flock-adapter-dsh build in FLOCK_TEST_DSH_WORKER"]
async fn test_dsh_plugin_create_session_rejects_streaming_session_in_another_room() {
    for conflict in [CreationConflict::Stream, CreationConflict::Workspace] {
        reject_in_worker(conflict).await;
    }
}

#[cfg(not(feature = "bundled-adapters"))]
async fn reject_in_worker(conflict: CreationConflict) {
    use flock_assets::AssetPaths;
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};
    use std::{env, fs};

    // The real worker uses its own SQLite connection. Only the Hub can see
    // sessions whose first stream delta arrived before any persisted reply.
    assert!(env::var_os("FLOCK_ADAPTER_PREFIX").is_none());
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let package = home.join("adapters/node_modules/@flock-hub/adapter-dsh");
    let bin = package
        .join("bin")
        .join(format!("{}-{}", env::consts::OS, env::consts::ARCH));
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        package.join("package.json"),
        json!({"name":"@flock-hub/adapter-dsh","flockAdapter":flock_plugin::PROTOCOL,
               "version":flock_plugin::VERSION})
        .to_string(),
    )
    .unwrap();
    fs::copy(
        env::var_os("FLOCK_TEST_DSH_WORKER").unwrap(),
        bin.join(format!("flock-adapter-dsh{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    let mut paths = AssetPaths::for_sandbox(
        home.into(),
        home.into(),
        home.join("dsh"),
        home.join("gemini"),
        home.join("repo"),
    );
    paths.installer.path_env = Some(String::new());
    let state = HubState::with_all_options_and_assets(
        FlockStore::open(home).unwrap(),
        None,
        Arc::new(SessionGraphEngine::new(SessionGraphConfig::isolated(
            home.join("index.db"),
        ))),
        home.join("sg.json"),
        Arc::new(flock_hub::state::LiveHarnessManager),
        paths,
    );
    assert!(state.runtime_adapter(HarnessKind::DshDesktop).is_some());
    reject_foreign_session(state, conflict).await;
}
