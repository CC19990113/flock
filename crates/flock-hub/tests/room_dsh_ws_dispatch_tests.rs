//! Out-of-process DSH must bind a newly created session before injection.
use flock_core::{
    ChatMessage, DeliveryRecord, DeliveryStatus, HarnessKind, PeerEndpoint, PeerPermissions,
    PeerProfile, RunState, WsAdapterMessage,
};
use flock_hub::{HubState, queue::run_queue_tick, ws::ws_adapter_handler};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::Arc;
use tokio::time::{Duration, sleep, timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[tokio::test]
async fn test_dsh_new_session_completion_before_ack_preserves_session_and_original_request() {
    let store = FlockStore::open_in_memory().unwrap();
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
    let mut state = HubState::new(store);
    Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/ws/adapter/{peer_id}",
            axum::routing::get(ws_adapter_handler),
        )
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    timeout(Duration::from_secs(8), async {
        while state.ws_bus.get_handle("dsh").await.is_none() {
            tokio::task::yield_now().await;
        }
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
                                json!({"session_id":"native","workspace_path":"/work/actual"})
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
    assert_eq!(session.workspace_path.as_deref(), Some("/work/actual"));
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
