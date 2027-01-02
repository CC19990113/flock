//! Drive the real queue through a failed receipt, retry and another request.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, SessionFilter,
    SessionRef,
};
use flock_hub::{HubState, queue::run_queue_tick};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, sleep, timeout};

#[derive(Default)]
struct Runtime(Mutex<Vec<AdapterDispatchRequest>>);

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Pi
    }
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
        true
    }
    async fn list_sessions(&self, _: &PeerProfile, _: &SessionFilter) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn resolve_auto_session(
        &self,
        _: &PeerProfile,
        _: &AdapterRoutingContext,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
    ) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn can_resume_session(&self, _: &PeerProfile, _: &str) -> bool {
        true
    }

    async fn dispatch(&self, request: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let mut calls = self.0.lock().unwrap();
        let actual_session_id = request.session_key.clone();
        calls.push(request);
        if calls.len() == 1 {
            return Err(FlockError::Internal(
                "delivery failed [codex_error retryable=false]".into(),
            ));
        }
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            channel: "cli".into(),
            delivered: true,
            defer_reason: None,
            direct_reply: None,
            token_usage: None,
        })
    }
}

fn publish(store: &FlockStore, id: &str, body: &str) {
    let root = id == "root";
    let (from, target, session) = if root {
        ("human", "alpha", "a1")
    } else {
        ("alpha", "beta", "b1")
    };
    let msg: ChatMessage = serde_json::from_value(json!({
        "room_id":"room", "id":id, "from_peer":from, "from_session":(!root).then_some("a1"),
        "content":body, "created_at":42, "reply_to":(!root).then_some("root")
    }))
    .unwrap();
    let delivery: DeliveryRecord = serde_json::from_value(json!({
        "room_id":"room", "id": format!("d-{id}"), "message_id":id, "from_peer":from,
        "target_peer":target, "target_session":session, "created_at":42, "updated_at":42,
        "status":if root {"delivered"} else {"queued"}, "delivered_at":root.then_some(42),
        "session_strategy":{"kind":"existing", "session_id":session}
    }))
    .unwrap();
    let rows = if id == "progress" {
        vec![]
    } else {
        vec![delivery]
    };
    store
        .publish_room_request(
            &msg,
            Some("main"),
            None,
            "Main",
            "node",
            &rows,
            None,
            &Default::default(),
        )
        .unwrap();
}

async fn tick_until(state: &Arc<HubState>, id: &str, status: DeliveryStatus) {
    timeout(Duration::from_secs(5), async {
        loop {
            run_queue_tick(state).await.unwrap();
            let row = state.store.get_delivery(id).unwrap().unwrap();
            if row.status.is_terminal() {
                assert_eq!(row.status, status, "{row:?}");
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn setup() -> Arc<HubState> {
    let store = FlockStore::open_in_memory().unwrap();
    let peers = ["alpha", "beta", "listener"].map(String::from);
    for id in &peers {
        store
            .upsert_peer(&PeerProfile {
                id: id.clone(),
                display_name: id.clone(),
                aliases: vec![],
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                harness_kind: HarnessKind::Pi,
                permissions: PeerPermissions {
                    dispatch_preference: DispatchPreference::CliOnly,
                    debounce_ms: 0,
                    ..Default::default()
                },
            })
            .unwrap();
    }
    store.ensure_room(Some("room"), None).unwrap();
    store.set_room_members("room", &peers).unwrap();
    store.set_room_ai_handoff_enabled("room", true).unwrap();
    publish(&store, "root", "Human original");
    publish(&store, "progress", "Old context @listener");
    let mut state = HubState::new(store);
    Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
    state
}

#[tokio::test]
async fn t16_only_successful_dispatch_consumes_context_and_history_never_wakes_a_peer() {
    let mut state = setup();
    let runtime = Arc::new(Runtime::default());
    Arc::get_mut(&mut state)
        .unwrap()
        .runtime_adapters
        .insert(runtime.kind(), runtime.clone());
    run_queue_tick(&state).await.unwrap();
    assert!(runtime.0.lock().unwrap().is_empty());

    publish(&state.store, "ask", "Direct request");
    tick_until(&state, "d-ask", DeliveryStatus::Failed).await;
    state.store.retry_delivery("d-ask").unwrap().unwrap();
    tick_until(&state, "d-ask", DeliveryStatus::Delivered).await;
    publish(&state.store, "next", "Another request");
    tick_until(&state, "d-next", DeliveryStatus::Delivered).await;

    let calls = runtime.0.lock().unwrap();
    assert_eq!(calls.len(), 3);
    for call in calls.iter() {
        assert_eq!(call.peer.id, "beta");
        assert_eq!(call.session_key, "b1");
        assert_eq!(call.messages.len(), 1);
        assert_eq!(call.messages[0].reply_to.as_deref(), Some("root"));
        assert_eq!(
            call.messages[0].content.matches("Human original").count(),
            1
        );
    }
    assert_eq!(calls[0].messages, calls[1].messages);
    let text = &calls[1].messages[0].content;
    assert!(text.contains("Old context @listener"));
    assert_eq!(text.matches("Direct request").count(), 1);
    let next = &calls[2].messages[0].content;
    assert!(next.contains("Another request"));
    assert!(!next.contains("Old context"));
    assert!(!next.contains("Direct request"));
    assert_eq!(
        state.store.get_message("ask").unwrap().unwrap().content,
        "Direct request"
    );
}

#[tokio::test]
async fn t16_ws_injection_retains_direct_metadata_and_advances_only_on_ack() {
    use flock_core::{RunState, WsAdapterMessage};
    use tokio_tungstenite::tungstenite::Message;

    let state = setup();
    state
        .store
        .upsert_session(&SessionRef {
            peer_id: "beta".into(),
            session_id: "b1".into(),
            title: None,
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at: 42,
            summary: None,
            stalled: false,
            busy_since: None,
        })
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/ws/adapter/{peer_id}",
            axum::routing::get(flock_hub::ws::ws_adapter_handler),
        )
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/adapter/beta"))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while state.ws_bus.get_handle("beta").await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for (key, text) in [("ask", "Direct request"), ("next", "Another request")] {
        publish(&state.store, key, text);
        let row = format!("d-{key}");
        let receive = async {
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                let frame: WsAdapterMessage =
                    serde_json::from_str(frame.to_text().unwrap()).unwrap();
                let response = match frame {
                    WsAdapterMessage::Ping { ts } => WsAdapterMessage::Pong { ts },
                    WsAdapterMessage::RpcRequest { id, method, params } => {
                        assert_eq!(method, "inject_prompt");
                        assert_eq!(params["session_id"], "b1");
                        assert_eq!(params["message_id"], key);
                        assert_eq!(params["from_session"], "a1");
                        assert_eq!(params["reply_to"], "root");
                        assert_eq!(params["channel_id"], "main");
                        let prompt = params["text"].as_str().unwrap();
                        assert_eq!(prompt.matches(text).count(), 1);
                        assert_eq!(prompt.matches("Human original").count(), 1);
                        assert_eq!(prompt.contains("Old context @listener"), key == "ask");
                        assert_eq!(
                            state.store.get_delivery(&row).unwrap().unwrap().status,
                            DeliveryStatus::Dispatched
                        );
                        WsAdapterMessage::RpcResponse {
                            id,
                            ok: true,
                            result: Some(json!({})),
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
                if matches!(response, WsAdapterMessage::RpcResponse { .. }) {
                    break;
                }
            }
        };
        tokio::join!(tick_until(&state, &row, DeliveryStatus::Delivered), receive);
    }
    socket.close(None).await.unwrap();
    server.abort();
}
