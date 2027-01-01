use async_trait::async_trait;
use flock_adapter_dsh::{DshLayout, DshRuntimeAdapter, normalize_dsh_timestamp_secs};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, ChatMessage, DispatchPreference, FlockError,
    HarnessKind, HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result,
    RoomChannelKey, RunState, SessionFilter, SessionRef, SessionStrategy, WsAdapterMessage,
    WsAdapterTransport, WsUiEvent, now_unix_ms,
};
use flock_store::{FlockStore, RoomChannelRole};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, broadcast};

struct MockWsTransport {
    connected: AtomicBool,
    rpc_calls: Mutex<Vec<(String, String, Value)>>,
    list_response: Mutex<Value>,
    create_response: Mutex<Value>,
    inject_delay: Mutex<Option<Duration>>,
    inject_started: Notify,
    list_count: AtomicUsize,
}

impl MockWsTransport {
    fn new(connected: bool) -> Self {
        Self {
            connected: AtomicBool::new(connected),
            rpc_calls: Mutex::new(Vec::new()),
            list_response: Mutex::new(json!([])),
            create_response: Mutex::new(json!({
                "session_id": "dsh-created-1",
                "title": "New DSH Session",
                "workspace_path": "/repo/alpha"
            })),
            inject_delay: Mutex::new(None),
            inject_started: Notify::new(),
            list_count: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> Vec<(String, String, Value)> {
        self.rpc_calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl WsAdapterTransport for MockWsTransport {
    async fn is_connected(&self, _peer_id: &str) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    async fn send_rpc(
        &self,
        peer_id: &str,
        method: &str,
        params: Value,
        _timeout: Duration,
    ) -> Result<Value> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(FlockError::Internal("ws disconnected".to_string()));
        }
        self.rpc_calls
            .lock()
            .unwrap()
            .push((peer_id.to_string(), method.to_string(), params));

        match method {
            "list_sessions" => {
                self.list_count.fetch_add(1, Ordering::SeqCst);
                Ok(self.list_response.lock().unwrap().clone())
            }
            "create_session" => Ok(self.create_response.lock().unwrap().clone()),
            "inject_prompt" => {
                self.inject_started.notify_waiters();
                let delay = *self.inject_delay.lock().unwrap();
                if let Some(d) = delay {
                    tokio::time::sleep(d).await;
                }
                Ok(json!({ "accepted": true }))
            }
            other => Err(FlockError::InvalidRequest(format!("unknown rpc {other}"))),
        }
    }

    async fn send_message(&self, _peer_id: &str, _msg: WsAdapterMessage) -> Result<()> {
        Ok(())
    }
}

fn dsh_peer(pref: DispatchPreference, allow_new_session: bool) -> PeerProfile {
    PeerProfile {
        id: "dsh".to_string(),
        display_name: "DSH Desktop".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::DshDesktop,
        capabilities: vec!["coding".to_string()],
        description: "DSH Desktop".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            allow_new_session,
            dispatch_preference: pref,
            ..PeerPermissions::default()
        },
    }
}

fn sample_msg(id: &str, room_id: &str, from_peer: &str, content: &str) -> ChatMessage {
    ChatMessage {
        id: id.to_string(),
        room_id: room_id.to_string(),
        from_peer: from_peer.to_string(),
        from_session: None,
        content: content.to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

#[test]
fn runtime_timestamp_normalization_supports_seconds_millis_micros_and_nanos() {
    let seconds = 1_774_576_703_i64;
    assert_eq!(normalize_dsh_timestamp_secs(seconds), seconds);
    assert_eq!(normalize_dsh_timestamp_secs(seconds * 1_000), seconds);
    assert_eq!(normalize_dsh_timestamp_secs(seconds * 1_000_000), seconds);
    assert_eq!(
        normalize_dsh_timestamp_secs(seconds * 1_000_000_000),
        seconds
    );
    let now = flock_core::now_unix_secs();
    for ts in [0, -1, i64::MIN] {
        let normalized = normalize_dsh_timestamp_secs(ts);
        assert!((now..=flock_core::now_unix_secs()).contains(&normalized));
    }
}
#[tokio::test]
async fn runtime_is_online_and_capabilities_respect_cli_only() {
    let tmp = TempDir::new().unwrap();
    let ws = Arc::new(MockWsTransport::new(true));
    let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home(tmp.path()), ws.clone());

    assert_eq!(adapter.kind(), HarnessKind::DshDesktop);
    let caps = adapter.capabilities();
    assert!(caps.supports_gui);
    assert!(!caps.supports_cli);
    assert!(caps.supports_live_stream);
    assert!(!caps.supports_hooks);
    assert!(!caps.supports_native_wait_inbox);

    assert!(
        adapter
            .is_online(&dsh_peer(DispatchPreference::AppFirst, true))
            .await
    );
    assert!(
        adapter
            .is_online(&dsh_peer(DispatchPreference::AppOnly, true))
            .await
    );
    assert!(
        !adapter
            .is_online(&dsh_peer(DispatchPreference::CliOnly, true))
            .await,
        "CliOnly must report DSH offline"
    );

    ws.connected.store(false, Ordering::SeqCst);
    assert!(
        !adapter
            .is_online(&dsh_peer(DispatchPreference::AppFirst, true))
            .await
    );
}

#[tokio::test]
async fn runtime_list_sessions_normalizes_ms_timestamps_and_routes_by_workspace() {
    let tmp = TempDir::new().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    let ws = Arc::new(MockWsTransport::new(true));
    *ws.list_response.lock().unwrap() = json!([
        {
            "peer_id": "dsh",
            "session_id": "s-beta-idle",
            "title": "Beta Idle",
            "workspace_path": "/repo/beta",
            "run_state": "idle",
            "updated_at": 1_774_576_703_000i64
        },
        {
            "peer_id": "dsh",
            "session_id": "s-alpha-busy",
            "title": "Alpha Busy",
            "workspace_path": "/repo/alpha",
            "run_state": "busy",
            "updated_at": 1_774_576_702i64
        },
        {
            "peer_id": "dsh",
            "session_id": "s-alpha-idle",
            "title": "Alpha Idle",
            "workspace_path": "/repo/alpha",
            "run_state": "idle",
            "updated_at": 1_774_576_701_500i64
        }
    ]);

    assert_eq!(
        normalize_dsh_timestamp_secs(1_774_576_703_000),
        1_774_576_703
    );
    assert_eq!(normalize_dsh_timestamp_secs(1_774_576_702), 1_774_576_702);

    let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home(tmp.path()), ws.clone())
        .with_store(store.clone());
    let peer = dsh_peer(DispatchPreference::AppFirst, true);

    let sessions = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(sessions.len(), 3);
    let beta = sessions
        .iter()
        .find(|s| s.session_id == "s-beta-idle")
        .unwrap();
    assert_eq!(
        beta.updated_at, 1_774_576_703,
        "ms timestamp > 1e11 must be normalized to secs"
    );
    // Persisted into store
    assert_eq!(
        store
            .get_session("dsh", "s-beta-idle")
            .unwrap()
            .unwrap()
            .updated_at,
        1_774_576_703
    );

    // Second call within 5s TTL uses cache (list_count remains 1)
    let _ = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(ws.list_count.load(Ordering::SeqCst), 1);

    // Workspace-aware routing: prefers Idle in caller workspace (/repo/alpha) over newer /repo/beta
    let chosen_alpha = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: Some("/repo/alpha".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(chosen_alpha.as_deref(), Some("s-alpha-idle"));

    // Unknown workspace + allow_new_session=true -> returns None so queue creates workspace-aligned session
    let chosen_gamma_new = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: Some("/repo/gamma".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(chosen_gamma_new, None);

    // Unknown workspace + allow_new_session=false -> falls back to global Idle (s-beta-idle is newest)
    let peer_no_new = dsh_peer(DispatchPreference::AppFirst, false);
    let chosen_gamma_fallback = adapter
        .resolve_auto_session(
            &peer_no_new,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: Some("/repo/gamma".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(chosen_gamma_fallback.as_deref(), Some("s-beta-idle"));

    // No caller workspace + allow_new_session=true -> None (never hijack an unrelated Idle session)
    let no_ws_new = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: None,
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(no_ws_new, None);

    // No caller workspace + allow_new_session=false -> falls back to global Idle
    let no_ws_denied = adapter
        .resolve_auto_session(
            &peer_no_new,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: None,
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(no_ws_denied.as_deref(), Some("s-beta-idle"));
}

#[tokio::test]
async fn runtime_inflight_guard_blocks_double_dispatch_and_releases_on_cancel() {
    let tmp = TempDir::new().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    store
        .upsert_session(&SessionRef {
            peer_id: "dsh".to_string(),
            session_id: "s-1".to_string(),
            title: Some("S1".to_string()),
            workspace_path: Some("/repo/alpha".to_string()),
            run_state: RunState::Idle,
            updated_at: 100,
            summary: None,

            stalled: false,
            busy_since: None,
        })
        .unwrap();

    let ws = Arc::new(MockWsTransport::new(true));
    *ws.inject_delay.lock().unwrap() = Some(Duration::from_secs(5));
    let adapter = Arc::new(
        DshRuntimeAdapter::new(DshLayout::from_dsh_home(tmp.path()), ws.clone())
            .with_store(store.clone()),
    );
    let peer = dsh_peer(DispatchPreference::AppFirst, true);

    let req1 = AdapterDispatchRequest {
        peer: peer.clone(),
        room_id: "room-1".to_string(),
        session_key: "s-1".to_string(),
        strategy: SessionStrategy::Existing {
            session_id: "s-1".to_string(),

            fallback_to_new: false,
        },
        messages: vec![sample_msg("m1", "room-1", "human", "first")],
        caller_workspace: Some("/repo/alpha".to_string()),
        is_new_session: false,
        timeout_secs: None,
        model: None,
    };
    let req2 = req1.clone();

    let adapter_bg = Arc::clone(&adapter);
    let handle = tokio::spawn(async move { adapter_bg.dispatch(req1).await });

    // Wait until first dispatch is inside `inject_prompt`
    ws.inject_started.notified().await;
    assert!(adapter.is_inflight("dsh", "s-1"));
    assert!(!adapter.is_session_idle(&peer, "s-1").await.unwrap());

    // Concurrent second dispatch must be blocked immediately with `defer_reason`
    let second = adapter.dispatch(req2.clone()).await.unwrap();
    assert!(!second.delivered);
    assert_eq!(
        second.defer_reason.as_deref(),
        Some("dispatch already in flight")
    );

    // Abort/cancel the first task mid-await -> RAII InflightGuard MUST drop & release the lock!
    handle.abort();
    let _ = handle.await;
    assert!(
        !adapter.is_inflight("dsh", "s-1"),
        "RAII guard must release lock when dispatch future is cancelled"
    );

    // Now clear delay and verify subsequent dispatch succeeds cleanly
    *ws.inject_delay.lock().unwrap() = None;
    let third = adapter.dispatch(req2).await.unwrap();
    assert!(third.delivered);
    assert_eq!(third.channel, "dsh_ws");
    assert_eq!(third.actual_session_id, "s-1");
}

#[tokio::test]
async fn runtime_create_session_inject_prompt_and_echo_safe_turn_completed() {
    let tmp = TempDir::new().unwrap();
    let store = FlockStore::open_in_memory().unwrap();
    let room = store
        .ensure_room(Some("room-echo"), Some("Echo Test"))
        .unwrap();
    let (ui_tx, mut ui_rx) = broadcast::channel::<WsUiEvent>(32);
    let notify = Arc::new(Notify::new());

    let ws = Arc::new(MockWsTransport::new(true));
    let adapter = DshRuntimeAdapter::new(DshLayout::from_dsh_home(tmp.path()), ws.clone())
        .with_store(store.clone())
        .with_ui_tx(ui_tx)
        .with_queue_notify(Arc::clone(&notify));
    let peer = dsh_peer(DispatchPreference::AppFirst, true);

    // Real dispatches always reference a persisted parent. Use a subset so a
    // fallback silently routed to main cannot satisfy this test.
    let channel = store
        .ensure_room_channel(
            &room.id,
            &RoomChannelKey::new(&[("node-a".into(), peer.id.clone())]).unwrap(),
            "DSH",
            "human",
            RoomChannelRole::Authority,
            None,
        )
        .unwrap();
    let first = sample_msg("m-in-1", &room.id, "human", "Audit crate");
    store.insert_message_in_channel(&first, &channel.channel_id).unwrap();

    // 1. New session dispatch: resolves cwd from caller_workspace, calls create_session + inject_prompt
    let outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: room.id.clone(),
            session_key: format!("__new__:{}", room.id),
            strategy: SessionStrategy::New {
                title: Some("Audit Task".to_string()),
                cwd: None,
            },
            messages: vec![first],
            caller_workspace: Some("/repo/alpha".to_string()),
            is_new_session: true,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();

    assert!(outcome.delivered);
    assert_eq!(outcome.channel, "dsh_ws");
    assert_eq!(outcome.actual_session_id, "dsh-created-1");

    let calls = ws.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1, "create_session");
    assert_eq!(calls[0].2["cwd"], json!("/repo/alpha"));
    assert_eq!(calls[0].2["title"], json!("Audit Task"));
    assert_eq!(calls[1].1, "inject_prompt");
    assert_eq!(calls[1].2["session_id"], json!("dsh-created-1"));
    assert_eq!(calls[1].2["room_id"], json!(room.id));
    assert_eq!(calls[1].2["message_id"], json!("m-in-1"));

    // Optimistic Busy state stored immediately
    assert_eq!(
        store
            .get_session("dsh", "dsh-created-1")
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Busy
    );

    // Idle can arrive before TurnCompleted and must not discard the parent.
    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::SessionStateChanged {
                peer_id: "dsh".into(),
                session_id: "dsh-created-1".into(),
                run_state: RunState::Idle,
                title: None,
                workspace_path: None,
                summary: None,
            },
        )
        .await
        .unwrap();

    // 2. TurnCompleted WITHOUT prior flock_send -> persists fallback reply + marks Idle + broadcasts
    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-created-1".to_string(),
                room_id: Some(room.id.clone()),
                content: "Fallback summary reply.".to_string(),
            },
        )
        .await
        .unwrap();

    assert_eq!(
        store
            .get_session("dsh", "dsh-created-1")
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Idle
    );
    let msgs = store.list_room_messages(&room.id, 20).unwrap();
    assert_eq!(msgs.len(), 2);
    let fallback = msgs.iter().find(|m| m.from_peer == "dsh").unwrap();
    assert_eq!(fallback.reply_to.as_deref(), Some("m-in-1"));
    assert_eq!(fallback.from_session.as_deref(), Some("dsh-created-1"));
    assert_eq!(fallback.content, "Fallback summary reply.");

    // Verify MessageCreated was broadcast
    let mut saw_message_created = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if let WsUiEvent::MessageCreated(m) = ev
            && m.message.id == fallback.id
        {
            assert_eq!(m.channel_id, channel.channel_id);
            saw_message_created = true;
        }
    }
    assert!(saw_message_created);

    // 3. Second dispatch where DSH calls `flock_send` -> TurnCompleted MUST NOT duplicate reply!
    let second = sample_msg("m-in-2", &room.id, "human", "Second turn");
    store.insert_message_in_channel(&second, &channel.channel_id).unwrap();
    let outcome2 = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: room.id.clone(),
            session_key: "dsh-created-1".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "dsh-created-1".to_string(),

                fallback_to_new: false,
            },
            messages: vec![second],
            caller_workspace: Some("/repo/alpha".to_string()),
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(outcome2.delivered);

    let outbound_via_flock_send = ChatMessage {
        id: "m-out-flock-send".to_string(),
        room_id: room.id.clone(),
        from_peer: "dsh".to_string(),
        from_session: Some("dsh-created-1".to_string()),
        content: "Explicit reply via flock_send".to_string(),
        reply_to: Some("m-in-2".to_string()),
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };
    store.insert_message(&outbound_via_flock_send).unwrap();
    adapter
        .on_outbound_message("dsh", &outbound_via_flock_send)
        .await;

    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-created-1".to_string(),
                room_id: Some(room.id.clone()),
                content: "Explicit reply via flock_send".to_string(),
            },
        )
        .await
        .unwrap();

    // Two prompts, one fallback and one explicit reply, no duplicate.
    let msgs_after = store.list_room_messages(&room.id, 20).unwrap();
    assert_eq!(msgs_after.len(), 4);
    assert!(msgs_after.iter().any(|m| m.id == "m-out-flock-send"));
}

#[tokio::test]
async fn runtime_new_session_inflight_guard_blocks_duplicate_session_spawn() {
    let tmp = TempDir::new().unwrap();
    let ws = Arc::new(MockWsTransport::new(true));
    *ws.inject_delay.lock().unwrap() = Some(Duration::from_secs(5));
    let adapter = Arc::new(DshRuntimeAdapter::new(
        DshLayout::from_dsh_home(tmp.path()),
        ws.clone(),
    ));
    let peer = dsh_peer(DispatchPreference::AppFirst, true);

    let req = AdapterDispatchRequest {
        peer: peer.clone(),
        room_id: "room-new".to_string(),
        session_key: "__new__:room-new".to_string(),
        strategy: SessionStrategy::New {
            title: None,
            cwd: Some("/repo/alpha".to_string()),
        },
        messages: vec![sample_msg("m1", "room-new", "human", "spawn once")],
        caller_workspace: None,
        is_new_session: true,
        timeout_secs: None,
        model: None,
    };

    let bg = Arc::clone(&adapter);
    let req_bg = req.clone();
    let handle = tokio::spawn(async move { bg.dispatch(req_bg).await });

    ws.inject_started.notified().await;
    assert!(
        !adapter
            .is_session_idle(&peer, "__new__:room-new")
            .await
            .unwrap()
    );

    let dup = adapter.dispatch(req).await.unwrap();
    assert!(!dup.delivered);
    assert_eq!(
        dup.defer_reason.as_deref(),
        Some("dispatch already in flight")
    );

    // Only ONE `create_session` RPC was ever issued
    let create_count = ws
        .calls()
        .iter()
        .filter(|(_, m, _)| m == "create_session")
        .count();
    assert_eq!(create_count, 1);

    handle.abort();
    let _ = handle.await;
    assert!(
        adapter
            .is_session_idle(&peer, "__new__:room-new")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn runtime_turn_completed_ignores_human_initiated_turns_and_clears_stale_dispatches() {
    let tmp = TempDir::new().unwrap();
    let store = FlockStore::open(tmp.path()).unwrap();
    let room_a = store.ensure_room(Some("room-a"), Some("Room A")).unwrap();
    let room_b = store.ensure_room(Some("room-b"), Some("Room B")).unwrap();

    let ws = Arc::new(MockWsTransport::new(true));
    let adapter = Arc::new(
        DshRuntimeAdapter::new(DshLayout::from_dsh_home(tmp.path()), ws.clone())
            .with_store(store.clone()),
    );
    let peer = dsh_peer(DispatchPreference::AppFirst, true);

    // 1. Human-initiated DSH turn (no active_dispatches) calling flock_send then emitting
    //    TurnCompleted with closing chatter MUST NOT persist bogus closing chatter into the room!
    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-human-1".to_string(),
                room_id: Some(room_a.id.clone()),
                content: "Sent to Antigravity!".to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        store.list_room_messages(&room_a.id, 20).unwrap().is_empty(),
        "human-initiated TurnCompleted must never persist closing chatter into room"
    );

    // 2. Unlike Idle, Offline ends the dispatch. A late completion must not
    //    persist or reuse Room A metadata after the session disconnects.
    let outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: room_a.id.clone(),
            session_key: "dsh-sess-stale".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "dsh-sess-stale".to_string(),

                fallback_to_new: false,
            },
            messages: vec![sample_msg("m-a1", &room_a.id, "human", "Room A prompt")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(outcome.delivered);

    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::SessionStateChanged {
                peer_id: "dsh".to_string(),
                session_id: "dsh-sess-stale".to_string(),
                run_state: RunState::Offline,
                title: None,
                workspace_path: None,
                summary: None,
            },
        )
        .await
        .unwrap();

    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-sess-stale".to_string(),
                room_id: Some(room_a.id.clone()),
                content: "Late stale turn completed".to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        store.list_room_messages(&room_a.id, 20).unwrap().is_empty(),
        "SessionStateChanged(Offline) must clear stale active_dispatches"
    );

    // 3. Cross-room mismatch: active dispatch for Room A, TurnCompleted arrives for Room B ->
    //    must NOT persist or leak Room A's reply_to/hop_count into Room B.
    let outcome2 = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: room_a.id.clone(),
            session_key: "dsh-sess-cross".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "dsh-sess-cross".to_string(),

                fallback_to_new: false,
            },
            messages: vec![sample_msg("m-a2", &room_a.id, "human", "Room A prompt 2")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(outcome2.delivered);

    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-sess-cross".to_string(),
                room_id: Some(room_b.id.clone()),
                content: "Wrong room reply".to_string(),
            },
        )
        .await
        .unwrap();
    assert!(store.list_room_messages(&room_a.id, 20).unwrap().is_empty());
    assert!(store.list_room_messages(&room_b.id, 20).unwrap().is_empty());

    // 4. Cancellation mid-inject_prompt rolls back active_dispatches via RAII drop guard.
    *ws.inject_delay.lock().unwrap() = Some(Duration::from_secs(5));
    let bg = Arc::clone(&adapter);
    let peer_bg = peer.clone();
    let room_a_id = room_a.id.clone();
    let handle = tokio::spawn(async move {
        bg.dispatch(AdapterDispatchRequest {
            peer: peer_bg,
            room_id: room_a_id,
            session_key: "dsh-sess-cancel".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "dsh-sess-cancel".to_string(),

                fallback_to_new: false,
            },
            messages: vec![sample_msg("m-cancel", "room-a", "human", "Cancel me")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
    });
    ws.inject_started.notified().await;
    handle.abort();
    let _ = handle.await;

    adapter
        .on_ws_message(
            "dsh",
            &WsAdapterMessage::TurnCompleted {
                peer_id: "dsh".to_string(),
                session_id: "dsh-sess-cancel".to_string(),
                room_id: Some(room_a.id.clone()),
                content: "Should not persist after cancelled inject_prompt".to_string(),
            },
        )
        .await
        .unwrap();
    assert!(
        store.list_room_messages(&room_a.id, 20).unwrap().is_empty(),
        "cancelled inject_prompt must roll back active_dispatches"
    );
}

#[test]
fn workspace_matches_does_not_treat_root_slash_as_wildcard() {
    use flock_adapter_dsh::runtime::workspace_matches;

    assert!(!workspace_matches("/", "/Users/admin/www/flock"));
    assert!(!workspace_matches("/Users/admin/www/flock", "/"));
    assert!(workspace_matches("/", "/"));
    assert!(!workspace_matches("", "/"));
    assert!(workspace_matches(
        "/Users/admin/www/flock",
        "/Users/admin/www/flock/"
    ));
    assert!(workspace_matches(
        "/Users/admin/www/flock/crates",
        "/Users/admin/www/flock"
    ));
    assert!(!workspace_matches(
        "/Users/admin/www/flock2",
        "/Users/admin/www/flock"
    ));
}
