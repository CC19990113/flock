//! `CodexRuntimeAdapter` transport selection & fallback tests (`codex app-server` first,
//! `codex exec --json` legacy fallback, `codex queue --resume` active-writer fallback).

use flock_adapter_codex::{CodexRuntimeAdapter, CodexTransportMode};

#[cfg(unix)]
#[path = "support/fake_codex.rs"]
mod fake_codex;

#[cfg(unix)]
use fake_codex::{FakeCodex, assert_zero_interference, pid_alive};
#[cfg(unix)]
use flock_adapter_codex::{
    CHATGPT_PEER_ID, CodexLayout, ElicitationHandler, ElicitationHandlerFactory,
    ElicitationRequestContext, ElicitationResolution, elicitation_decline_result,
};
#[cfg(unix)]
use flock_core::{
    AdapterDispatchRequest, ChatMessage, DispatchPreference, HarnessKind, HarnessRuntimeAdapter,
    PeerEndpoint, PeerPermissions, PeerProfile, RunState, SessionStrategy, StreamDeltaKind,
    WsUiEvent, now_unix_ms,
};
#[cfg(unix)]
use flock_store::FlockStore;
#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tempfile::TempDir;

#[cfg(unix)]
fn peer() -> PeerProfile {
    PeerProfile {
        id: CHATGPT_PEER_ID.to_string(),
        display_name: "ChatGPT".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::ChatGpt,
        capabilities: vec!["coding".to_string()],
        description: "ChatGPT (Codex CLI)".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: DispatchPreference::CliOnly,
            ..PeerPermissions::default()
        },
    }
}

#[cfg(unix)]
fn msg(room: &str) -> ChatMessage {
    ChatMessage {
        id: "m-1".to_string(),
        room_id: room.to_string(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "open Google Chrome".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    }
}

#[cfg(unix)]
fn new_req(room: &str, ws: &Path) -> AdapterDispatchRequest {
    AdapterDispatchRequest {
        peer: peer(),
        room_id: room.to_string(),
        session_key: format!("__new__:{room}"),
        strategy: SessionStrategy::New {
            cwd: Some(ws.display().to_string()),
            title: None,
        },
        messages: vec![msg(room)],
        caller_workspace: Some(ws.display().to_string()),
        is_new_session: true,
        timeout_secs: None,
        model: None,
    }
}

#[cfg(unix)]
fn existing_req(room: &str, sid: &str, ws: &Path) -> AdapterDispatchRequest {
    AdapterDispatchRequest {
        peer: peer(),
        room_id: room.to_string(),
        session_key: sid.to_string(),
        strategy: SessionStrategy::Existing {
            session_id: sid.to_string(),
        
            fallback_to_new: false,
        },
        messages: vec![msg(room)],
        caller_workspace: Some(ws.display().to_string()),
        is_new_session: false,
        timeout_secs: None,
        model: None,
    }
}

#[cfg(unix)]
struct Env {
    _tmp: TempDir,
    home: PathBuf,
    layout: CodexLayout,
}

#[cfg(unix)]
fn env() -> Env {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let layout = CodexLayout::from_roots(home.clone(), home.join(".codex"));
    Env {
        _tmp: tmp,
        home,
        layout,
    }
}

#[cfg(unix)]
fn runtime(
    e: &Env,
    fake: &FakeCodex,
    ui_tx: tokio::sync::broadcast::Sender<WsUiEvent>,
) -> CodexRuntimeAdapter {
    let store = FlockStore::open_in_memory().unwrap();
    CodexRuntimeAdapter::new()
        .with_layout(e.layout.clone())
        .with_store(store)
        .with_ui_tx(ui_tx)
        .with_binary_override(Some(fake.bin.clone()), false)
        .with_app_server_handshake_timeout(Duration::from_secs(10))
}

#[cfg(unix)]
fn all_dead(fake: &FakeCodex) -> bool {
    fake.pids().into_iter().all(|p| !pid_alive(p))
}

#[test]
fn transport_mode_defaults_to_app_server_first() {
    assert_eq!(CodexTransportMode::default(), CodexTransportMode::AppServerFirst);
    assert_eq!(
        CodexRuntimeAdapter::new().transport_mode(),
        CodexTransportMode::AppServerFirst
    );
    assert_eq!(
        CodexRuntimeAdapter::new()
            .with_transport_mode(CodexTransportMode::ExecOnly)
            .transport_mode(),
        CodexTransportMode::ExecOnly
    );
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_dispatches_over_app_server_and_auto_approves_computer_use() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "elicit-cua");
    let (tx, mut rx) = tokio::sync::broadcast::channel::<WsUiEvent>(256);
    let rt = runtime(&e, &fake, tx);

    let out = rt.dispatch(new_req("room-a", &e.home)).await.unwrap();
    assert!(out.delivered);
    assert_eq!(out.channel, "cli");
    assert_eq!(out.actual_session_id, "thr-app-1");
    assert_eq!(out.direct_reply.as_deref(), Some("Hello from app-server"));
    assert!(rt.is_session_idle(&peer(), "thr-app-1").await.unwrap());

    assert_eq!(fake.argvs(), vec![vec!["app-server".to_string()]]);
    assert_eq!(
        fake.entry("elicitation-response").unwrap()["result"]["action"],
        "accept"
    );
    let turn_start = fake
        .received()
        .into_iter()
        .find(|m| m["method"] == "turn/start")
        .unwrap();
    let prompt = turn_start["params"]["input"][0]["text"].as_str().unwrap();
    assert!(prompt.contains("[Flock room=room-a]"));
    assert!(prompt.contains("open Google Chrome"));
    assert_zero_interference(&fake);
    assert!(all_dead(&fake));

    let mut saw_busy = false;
    let mut saw_audit = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            WsUiEvent::SessionUpdated(s)
                if s.session_id == "thr-app-1" && s.run_state == RunState::Busy =>
            {
                saw_busy = true
            }
            WsUiEvent::StreamDelta(d)
                if d.kind == StreamDeltaKind::Status && d.delta.contains("Auto-approved") =>
            {
                saw_audit = true
            }
            _ => {}
        }
    }
    assert!(saw_busy, "discovered thread must be marked busy mid-flight");
    assert!(saw_audit, "elicitation audit must reach the UI stream");
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_falls_back_to_exec_for_legacy_binaries() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "legacy");
    let (tx, _rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt = runtime(&e, &fake, tx);

    let out = rt.dispatch(new_req("room-b", &e.home)).await.unwrap();
    assert!(out.delivered);
    assert_eq!(out.actual_session_id, "thr-exec");
    assert_eq!(out.direct_reply.as_deref(), Some("Reply from exec"));
    let argvs = fake.argvs();
    assert_eq!(argvs.len(), 2);
    assert_eq!(argvs[0], vec!["app-server".to_string()]);
    assert_eq!(&argvs[1][..3], ["exec", "--skip-git-repo-check", "--json"]);
    assert_zero_interference(&fake);

    // Mock scripts printing exec NDJSON for any argv are detected without waiting.
    let mock = FakeCodex::new(&e.home, "exec-json-only");
    let (tx2, _rx2) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt2 = runtime(&e, &mock, tx2);
    let started = std::time::Instant::now();
    let out = rt2.dispatch(new_req("room-c", &e.home)).await.unwrap();
    assert_eq!(out.actual_session_id, "thr-exec");
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(all_dead(&mock));
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_never_duplicates_turn_when_app_server_dies_after_turn_start() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "crash-mid-turn");
    let (tx, _rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt = runtime(&e, &fake, tx);
    let err = rt.dispatch(new_req("room-k", &e.home)).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("exited before the turn completed"), "{msg}");
    assert!(msg.contains("simulated crash"), "{msg}");
    // AppServerFirst must NOT fall back to `codex exec` once turn/start was delivered.
    assert_eq!(fake.argvs(), vec![vec!["app-server".to_string()]]);
    assert!(rt.is_session_idle(&peer(), "thr-app-1").await.unwrap());
    assert!(all_dead(&fake));
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_app_server_only_does_not_fall_back() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "legacy");
    let (tx, _rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt = runtime(&e, &fake, tx).with_transport_mode(CodexTransportMode::AppServerOnly);
    let err = rt.dispatch(new_req("room-d", &e.home)).await.unwrap_err();
    assert!(err.to_string().contains("app-server"), "{err}");
    assert_eq!(fake.argvs(), vec![vec!["app-server".to_string()]]);
    // Busy guard is released even on error.
    assert!(rt.is_session_idle(&peer(), "__new__:room-d").await.unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_exec_only_never_spawns_app_server() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "basic");
    let (tx, _rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt = runtime(&e, &fake, tx).with_transport_mode(CodexTransportMode::ExecOnly);
    let out = rt.dispatch(new_req("room-e", &e.home)).await.unwrap();
    assert_eq!(out.actual_session_id, "thr-exec");
    assert!(fake.argvs().iter().all(|a| a[0] != "app-server"));
    assert_zero_interference(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_queues_when_app_server_resume_hits_active_writer() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "locked");
    let (tx, _rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);
    let rt = runtime(&e, &fake, tx);
    let out = rt
        .dispatch(existing_req("room-f", "sess-locked", &e.home))
        .await
        .unwrap();
    assert!(out.delivered);
    assert_eq!(out.actual_session_id, "sess-locked");
    assert_eq!(out.direct_reply, None);
    assert!(rt.is_session_idle(&peer(), "sess-locked").await.unwrap());

    let argvs = fake.argvs();
    assert_eq!(argvs[0], vec!["app-server".to_string()]);
    let queue = argvs.iter().find(|a| a[0] == "queue").expect("queue fallback");
    assert_eq!(
        queue,
        &vec![
            "queue".to_string(),
            "--thread".to_string(),
            "sess-locked".to_string(),
            "--message".to_string(),
            queue[4].clone(),
            "--resume".to_string(),
        ]
    );
    assert!(queue[4].contains("open Google Chrome"));
    assert!(
        argvs.iter().all(|a| a[0] != "exec"),
        "active writer must queue, not exec"
    );
    let resume = fake
        .received()
        .into_iter()
        .find(|m| m["method"] == "thread/resume")
        .unwrap();
    assert_eq!(resume["params"]["threadId"], "sess-locked");
    assert_zero_interference(&fake);
    assert!(all_dead(&fake));
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_applies_peer_elicitation_policy_from_permissions() {
    use flock_core::ElicitationPolicy;

    // DenyAll: even Computer Use is declined and surfaced as ApprovalBlocked.
    let e = env();
    let fake = FakeCodex::new(&e.home, "elicit-cua");
    let (tx, mut rx) = tokio::sync::broadcast::channel::<WsUiEvent>(256);
    let rt = runtime(&e, &fake, tx);
    let mut req = new_req("room-h", &e.home);
    req.peer.permissions.elicitation_policy = ElicitationPolicy::DenyAll;
    let out = rt.dispatch(req).await.unwrap();
    assert!(out.delivered);
    assert_eq!(
        fake.entry("elicitation-response").unwrap()["result"],
        serde_json::json!({ "action": "decline" })
    );
    let mut blocked = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let WsUiEvent::ApprovalBlocked(b) = ev {
            blocked.push(b);
        }
    }
    assert!(
        blocked
            .iter()
            .any(|b| b.reason.contains("deny_all") && b.request_id.as_deref() == Some("0")),
        "{blocked:?}"
    );

    // ApproveAll: a non-CUA connector is accepted for the session.
    let fake2 = FakeCodex::new(&e.home, "elicit-other");
    let (tx2, _rx2) = tokio::sync::broadcast::channel::<WsUiEvent>(256);
    let rt2 = runtime(&e, &fake2, tx2);
    let mut req2 = new_req("room-i", &e.home);
    req2.peer.permissions.elicitation_policy = ElicitationPolicy::ApproveAll;
    rt2.dispatch(req2).await.unwrap();
    assert_eq!(
        fake2.entry("elicitation-response").unwrap()["result"],
        serde_json::json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
    );

    // Default (ApproveComputerUse): non-CUA connector declined.
    let fake3 = FakeCodex::new(&e.home.join("default-policy"), "elicit-other");
    let (tx3, _rx3) = tokio::sync::broadcast::channel::<WsUiEvent>(256);
    let rt3 = runtime(&e, &fake3, tx3);
    rt3.dispatch(new_req("room-j", &e.home)).await.unwrap();
    assert_eq!(
        fake3.entry("elicitation-response").unwrap()["result"]["action"],
        "decline"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_uses_per_peer_elicitation_handler_factory() {
    let e = env();
    let fake = FakeCodex::new(&e.home, "elicit-cua");
    let (tx, mut rx) = tokio::sync::broadcast::channel::<WsUiEvent>(256);
    let peers_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&peers_seen);
    let factory: ElicitationHandlerFactory = Arc::new(move |p: &PeerProfile| {
        seen.lock().unwrap().push(p.id.clone());
        let deny_all: Arc<dyn ElicitationHandler> =
            Arc::new(|_: &Value, c: &ElicitationRequestContext| ElicitationResolution {
                result: elicitation_decline_result(),
                audit: None,
                blocked: Some(flock_core::ApprovalBlockedPayload {
                    peer_id: c.peer_id.clone(),
                    session_id: c.session_id.clone(),
                    room_id: c.room_id.clone(),
                    reason: "deny_all policy".to_string(),
                    request_id: c.request_id.clone(),
                }),
            });
        deny_all
    });
    let rt = runtime(&e, &fake, tx).with_elicitation_handler_factory(factory);
    let out = rt.dispatch(new_req("room-g", &e.home)).await.unwrap();
    assert!(out.delivered);
    assert_eq!(peers_seen.lock().unwrap().as_slice(), [CHATGPT_PEER_ID]);
    assert_eq!(
        fake.entry("elicitation-response").unwrap()["result"]["action"],
        "decline"
    );
    let mut saw_block = false;
    while let Ok(ev) = rx.try_recv() {
        if let WsUiEvent::ApprovalBlocked(b) = ev
            && b.reason == "deny_all policy"
        {
            assert_eq!(b.session_id, "thr-app-1");
            assert_eq!(b.room_id.as_deref(), Some("room-g"));
            saw_block = true;
        }
    }
    assert!(saw_block);
}
