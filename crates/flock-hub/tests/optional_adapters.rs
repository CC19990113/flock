#![cfg(not(feature = "bundled-adapters"))]
//! Exercise the same initialization path as the daemon in a clean, isolated home.
use flock_core::{HarnessKind, HarnessTarget};
use flock_hub::{HubState, default_installer_registry};
use flock_installer::InstallerPaths;
use flock_store::FlockStore;
use std::process::Command;

#[test]
fn empty_installation_starts_and_explains_how_to_install_pi() {
    if std::env::var_os("FLOCK_TEST_EMPTY_ADAPTERS").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "empty_installation_starts_and_explains_how_to_install_pi",
            ])
            .env("FLOCK_TEST_EMPTY_ADAPTERS", "1")
            .env("FLOCK_HOME", home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("FLOCK_ADAPTER_PREFIX", home.path().join("adapters"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let paths = InstallerPaths::from_env();
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    assert!(state.runtime_adapters.is_empty());
    assert!(state.asset_paths.provider_for("pi").is_none());
    assert!(state.asset_paths.canonical_skill_dir("dsh").is_none());
    assert!(
        !state
            .asset_paths
            .mcp_scan_targets()
            .iter()
            .any(|t| t.harness == "antigravity")
    );
    assert_eq!(state.sessiongraph.scanners().len(), 1);
    let error = default_installer_registry()
        .apply_target(&paths, HarnessTarget::Pi, true)
        .unwrap_err();
    assert!(
        error.to_string().contains("@flock-hub/adapter-pi"),
        "{error}"
    );
}

#[cfg(unix)]
fn dispatch_request(
    paths: &InstallerPaths,
    peer: flock_core::PeerProfile,
) -> flock_core::AdapterDispatchRequest {
    use flock_core::{AdapterDispatchRequest, ChatMessage, SessionStrategy};
    AdapterDispatchRequest {
        peer,
        room_id: "room".into(),
        session_key: "session-a".into(),
        strategy: SessionStrategy::Auto,
        caller_workspace: Some(paths.home_dir.display().to_string()),
        is_new_session: true,
        timeout_secs: Some(10),
        model: None,
        messages: vec![ChatMessage {
            id: "msg".into(),
            room_id: "room".into(),
            from_peer: "human".into(),
            from_session: None,
            content: "hello".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 1,
            token_usage: None,
        }],
    }
}

/// Invoked by the package test after npm installs Pi into a temporary prefix.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the packed Pi adapter and isolated HOME"]
async fn pi_package_round_trip() {
    use std::time::Duration;
    let paths = InstallerPaths::from_env();
    assert_eq!(paths.home_dir, paths.flock_home);
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    let pi = state
        .runtime_adapter(HarnessKind::Pi)
        .expect("Pi package discovered");
    assert!(state.runtime_adapter(HarnessKind::Kimi).is_none());
    let peer = state.store.get_peer("pi").unwrap().unwrap();
    assert!(pi.is_online(&peer).await);
    let asset = state.asset_paths.provider_for("pi").unwrap();
    assert_eq!(
        asset.mcp_targets(&state.asset_paths)[0].config_path,
        paths.home_dir.join(".pi/agent/mcp.json")
    );
    assert!(
        default_installer_registry()
            .get_by_id("pi")
            .unwrap()
            .detect(&paths)
            .unwrap()
            .installed
    );
    let sandbox = paths.home_dir.join("different-home");
    let sandbox_paths = InstallerPaths::for_sandbox(
        sandbox.clone(),
        sandbox.join("flock"),
        sandbox.join("dsh"),
        sandbox.join("gemini"),
        sandbox.join("repo"),
    );
    assert!(
        !default_installer_registry()
            .get_by_id("pi")
            .unwrap()
            .detect(&sandbox_paths)
            .unwrap()
            .installed
    );
    let dir = paths.home_dir.join(".pi/agent/sessions/--workspace--");
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("2026-12-29T03-03-31-215Z_01a2bfc0-c48d-7254-873d-630149cd3e25.jsonl");
    std::fs::write(&log, r#"{"type":"session","version":3,"id":"01a2bfc0-c48d-7254-873d-630149cd3e25","timestamp":"2026-12-29T03:03:31.215Z","cwd":"/workspace"}
{"type":"message","id":"m1","timestamp":"2026-12-29T03:03:34.000Z","message":{"role":"user","content":"history check"}}
"#).unwrap();
    let scanner = state
        .sessiongraph
        .scanners()
        .iter()
        .find(|s| s.source_id() == "pi")
        .unwrap();
    let cfg = state.sessiongraph.config();
    let scan = scanner.scan_with_health(cfg);
    assert!(scan.is_complete(), "{scan:?}");
    assert_eq!(scan.items.len(), 1);
    let session = scanner
        .parse(
            &scan.items[0],
            &flock_sessiongraph::ParseLimits {
                max_entry_chars: 500,
                tool_call_chars: 200,
            },
        )
        .unwrap();
    assert!(
        session
            .entries
            .iter()
            .any(|e| e.text.contains("history check"))
    );
    let req = dispatch_request(&paths, peer.clone());
    let reply = pi.dispatch(req.clone()).await.unwrap();
    assert!(reply.delivered);
    if std::env::var_os("FLOCK_TEST_REAL_PI").is_some() {
        // The offline extension consumes the turn before inference and records Pi's own ID.
        let accepted = std::fs::read_to_string(paths.home_dir.join("accepted")).unwrap();
        assert!(!accepted.is_empty());
        assert_eq!(reply.actual_session_id, accepted);
        assert!(reply.direct_reply.is_none());
    } else {
        assert_eq!(reply.actual_session_id, "pi-live");
        assert_eq!(reply.direct_reply.as_deref(), Some("hello back"));
    }
    let mut pending = req;
    pending.messages[0].content = "WAIT_FOR_CANCEL".into();
    let again = pending.clone();
    let task = tokio::spawn({
        let pi = pi.clone();
        async move { pi.dispatch(pending).await }
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        while !paths.home_dir.join("waiting").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    pi.cancel_session(&peer, "session-a").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(pi.is_session_idle(&peer, "session-a").await.unwrap());
    std::fs::remove_file(paths.home_dir.join("waiting")).unwrap();
    let task = tokio::spawn({
        let pi = pi.clone();
        async move { pi.dispatch(again).await }
    });
    tokio::time::timeout(Duration::from_secs(4), async {
        while !paths.home_dir.join("waiting").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    uninstall_pi(&paths);
    assert!(!pi.is_online(&peer).await);
    assert!(!scanner.scan_with_health(cfg).is_complete());
    assert!(log.exists());
    pi.cancel_session(&peer, "session-a").await.unwrap();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(cancelled.is_err(), "{cancelled:?}");
    assert!(pi.is_session_idle(&peer, "session-a").await.is_err());
    let restarted = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    assert!(restarted.runtime_adapter(HarnessKind::Pi).is_none());
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires the packed Codex adapter and offline app-server fixture"]
async fn codex_approval_round_trip() {
    use flock_core::{RoomApprovalDecision, RoomApprovalKind, RoomApprovalStatus, WsUiEvent};
    use std::time::Duration;

    let paths = InstallerPaths::from_env();
    assert_eq!(paths.home_dir, paths.flock_home);
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    state
        .store
        .ensure_room(Some("room"), Some("Review"))
        .unwrap();
    let peer = state.store.get_peer("chatgpt").unwrap().unwrap();
    let adapter = state.runtime_adapter(HarnessKind::ChatGpt).unwrap();
    let req = dispatch_request(&paths, peer);
    let mut ui = state.ui_tx.subscribe();
    let turn = tokio::spawn(async move { adapter.dispatch(req).await });
    let approval = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let WsUiEvent::ApprovalRequested(request) = ui.recv().await.unwrap() {
                break request;
            }
        }
    })
    .await
    .expect("the packaged worker must forward its approval request");
    assert_eq!(approval.room_id, "room");
    assert_eq!(approval.peer_id, "chatgpt");
    assert_eq!(approval.kind, RoomApprovalKind::FileChange);
    let resolved = state
        .approval_broker
        .resolve(
            &state.store,
            &state.ui_tx,
            &approval.id,
            RoomApprovalDecision::Deny,
            None,
            None,
        )
        .unwrap();
    assert_eq!(resolved.status, RoomApprovalStatus::Denied);
    let result = tokio::time::timeout(Duration::from_secs(5), turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.actual_session_id, "approval-session");
    assert_eq!(result.direct_reply.as_deref(), Some("kept unchanged"));
}

#[test]
#[ignore = "requires all ten local npm packs in an isolated HOME"]
fn all_packages_preserve_identities() {
    let paths = InstallerPaths::from_env();
    assert_eq!(paths.home_dir, paths.flock_home);
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    let registry = default_installer_registry();
    assert_eq!(registry.all().len(), 10);
    assert_eq!(state.runtime_adapters.len(), 10);
    for adapter in registry.all() {
        let desc = adapter.descriptor();
        assert!(!adapter.is_external_placeholder(), "{}", desc.id);
        let peer = state.store.get_peer(desc.peer_id).unwrap().unwrap();
        let runtime = state.runtime_adapter(peer.harness_kind).unwrap();
        assert_eq!(runtime.kind(), peer.harness_kind);
        let assets = state.asset_paths.provider_for(desc.peer_id).unwrap();
        assert_eq!(assets.peer_id(), desc.peer_id);
        let source = flock_hub::sessiongraph_source_for_harness(peer.harness_kind).unwrap();
        assert!(
            state
                .sessiongraph
                .scanners()
                .iter()
                .any(|s| s.source_id() == source)
        );
    }
}

fn uninstall_pi(paths: &InstallerPaths) {
    let prefix = paths.home_dir.join("adapters");
    assert_eq!(std::env::var_os("FLOCK_ADAPTER_PREFIX").unwrap(), prefix);
    assert!(
        Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
            .args([
                "uninstall",
                "--ignore-scripts",
                "--offline",
                "--no-audit",
                "--no-fund",
                "--prefix"
            ])
            .arg(prefix)
            .arg("@flock-hub/adapter-pi")
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires installed adapters in an isolated HOME"]
async fn duplex_callbacks_and_independent_uninstall() {
    use axum::{Router, routing::get};
    use flock_core::{ChatMessage, SessionFilter, WsAdapterMessage};
    use futures_util::{SinkExt, StreamExt};
    use std::{sync::Arc, time::Duration};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let paths = InstallerPaths::from_env();
    assert_eq!(paths.home_dir, paths.flock_home);
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    let ag = state.antigravity_adapter();
    let waiting = tokio::spawn({
        let ag = ag.clone();
        async move { ag.wait_inbox("conversation", 20).await.unwrap() }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !ag.inbox().has_waiter("conversation").await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    uninstall_pi(&paths);
    ag.inbox()
        .push_messages(
            "conversation",
            vec![ChatMessage {
                id: "msg".into(),
                room_id: "room".into(),
                from_peer: "human".into(),
                from_session: None,
                content: "still here".into(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: 1,
                token_usage: None,
            }],
        )
        .await;
    let wake = waiting.await.unwrap();
    assert!(!wake.timed_out);
    assert_eq!(wake.messages[0].content, "still here");

    let router = Router::new()
        .route(
            "/ws/adapter/{peer_id}",
            get(flock_hub::ws::ws_adapter_handler),
        )
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
        .await
        .unwrap();
    let respond = tokio::spawn(async move {
        let mut methods = vec![];
        while let Some(Ok(message)) = ws.next().await {
            let Message::Text(data) = message else {
                continue;
            };
            if let WsAdapterMessage::RpcRequest { id, method, .. } =
                serde_json::from_str(&data).unwrap()
            {
                let result = if method == "list_sessions" {
                    serde_json::json!([{"peer_id":"dsh","session_id":"dsh-test"}])
                } else {
                    serde_json::Value::Null
                };
                let reply = WsAdapterMessage::RpcResponse {
                    id,
                    ok: true,
                    result: Some(result),
                    error: None,
                };
                ws.send(Message::Text(serde_json::to_string(&reply).unwrap().into()))
                    .await
                    .unwrap();
                methods.push(method.clone());
                if method == "cancel_session" {
                    break;
                }
            }
        }
        methods
    });
    let peer = state.store.get_peer("dsh").unwrap().unwrap();
    let adapter = state.runtime_adapter(HarnessKind::DshDesktop).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !adapter.is_online(&peer).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let sessions = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert!(sessions.iter().any(|s| s.session_id == "dsh-test"));
    adapter.cancel_session(&peer, "dsh-test").await.unwrap();
    assert_eq!(respond.await.unwrap(), ["list_sessions", "cancel_session"]);
    server.abort();
}

#[tokio::test]
#[ignore = "requires the one-shot worker exit fixture"]
async fn worker_exit_does_not_replay_a_request() {
    use flock_core::{DeliveryStatus, SendMessageRequest, SessionStrategy, TargetRoute};
    use flock_hub::queue::{run_queue_tick, validate_and_enqueue};
    use std::time::Duration;

    let paths = InstallerPaths::from_env();
    assert_eq!(paths.home_dir, paths.flock_home);
    let state = HubState::for_daemon(FlockStore::open(&paths.flock_home).unwrap(), None, None);
    let pi = state.runtime_adapter(HarnessKind::Pi).unwrap();
    let mut peer = state.store.get_peer("pi").unwrap().unwrap();
    peer.permissions.debounce_ms = 0;
    peer.permissions.max_retries = 3;
    peer.permissions.retry_backoff_ms = 0;
    state.store.upsert_peer(&peer).unwrap();
    let sent = validate_and_enqueue(
        &state,
        SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: None,
            room_title: None,
            targets: vec![TargetRoute {
                peer_id: peer.id.clone(),
                session_strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(paths.home_dir.display().to_string()),
                },
                model: None,
            }],
            content: "deliver once".into(),
            reply_to: None,
            attachments: None,
        },
    )
    .await
    .unwrap();
    let id = &sent.deliveries[0].id;
    let delivery = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            run_queue_tick(&state).await.unwrap();
            let row = state.store.get_delivery(id).unwrap().unwrap();
            if row.status.is_terminal() || row.attempts > 1 || row.next_retry_at.is_some() {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(paths.home_dir.join("reply-dropped").exists());
    assert_eq!(delivery.status, DeliveryStatus::Failed, "{delivery:?}");
    assert_eq!(delivery.attempts, 1);
    assert!(delivery.next_retry_at.is_none());
    assert!(
        delivery
            .last_error
            .unwrap()
            .contains("check the client history")
    );
    pi.list_sessions(&peer, &flock_core::SessionFilter::default())
        .await
        .unwrap();
}
