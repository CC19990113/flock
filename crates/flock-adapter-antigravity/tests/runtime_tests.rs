use axum::routing::post;
use axum::{Json, Router};
use flock_adapter_antigravity::{
    AgyCliMode, AgyStreamParser, AntigravityHookLsEnv, AntigravityHookPayload,
    AntigravityHookRequest, AntigravityHookResponse, AntigravityLayout, AntigravityRuntimeAdapter,
    AntigravitySidecarBridge, RegisterAntigravityEnvRequest, SidecarCommandResultRequest,
    SidecarSendError, WaitInboxResponse, build_agy_args, router,
};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, ChatMessage, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, RunState, SessionFilter,
    SessionRef, SessionStrategy, StreamDeltaKind, WsUiEvent,
};
use flock_store::FlockStore;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

fn make_peer(pref: DispatchPreference) -> PeerProfile {
    let mut perms = PeerPermissions::default();
    perms.dispatch_preference = pref;
    PeerProfile {
        id: "antigravity".to_string(),
        display_name: "Antigravity".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Antigravity,
        capabilities: vec!["coding".to_string()],
        description: "Antigravity".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: perms,
    }
}

fn make_msg(id: &str, room_id: &str, from_peer: &str, content: &str) -> ChatMessage {
    ChatMessage {
        id: id.to_string(),
        room_id: room_id.to_string(),
        from_peer: from_peer.to_string(),
        from_session: None,
        content: content.to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: Vec::new(),
        created_at: 1_765_188_000_000,
    }
}

fn create_mock_summaries_db(db_path: &Path) {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            preview TEXT,
            step_count INTEGER,
            last_modified_time INTEGER,
            workspace_uris TEXT,
            status TEXT,
            project_id TEXT,
            parent_conversation_id TEXT,
            not_fully_idle INTEGER,
            killed INTEGER,
            app_data_dir TEXT
        );
        INSERT INTO conversation_summaries VALUES (
            'conv-db-1', 'Summary DB Session', 'db preview', 4, 1765188000000,
            '["file:///Users/dev/flock"]', 'CASCADE_RUN_STATUS_IDLE', 'proj-1', NULL, 0, 0, 'antigravity'
        );
        INSERT INTO conversation_summaries VALUES (
            'conv-ls-1', 'DB Enriched LS Title', 'ls preview', 2, 1765188000000,
            '["file:///Users/dev/flock"]', 'CASCADE_RUN_STATUS_IDLE', 'proj-1', NULL, 0, 0, 'antigravity'
        );
        "#,
    )
    .unwrap();
}

// ============================================================================
// 1. `cli_stream`: Command Builder & NDJSON Stream Parser Tests
// ============================================================================

#[test]
fn agy_cli_args_are_strictly_zero_interference() {
    let args_new = build_agy_args(
        &AgyCliMode::New {
            cwd: Some("/Users/dev/flock".to_string()),
            project_id: Some("proj-flock-1".to_string()),
        },
        "Review PR",
        false,
    );
    assert_eq!(
        args_new,
        vec![
            "-p=Review PR",
            "--output-format",
            "stream-json",
            "--project",
            "proj-flock-1",
            "--add-dir",
            "/Users/dev/flock",
        ]
    );

    let args_resume = build_agy_args(
        &AgyCliMode::Resume {
            session_id: "conv-abc".to_string(),
            cwd: None,
        },
        "-leading-dash-prompt",
        false,
    );
    assert_eq!(
        args_resume,
        vec![
            "-p=-leading-dash-prompt",
            "--output-format",
            "stream-json",
            "--resume",
            "conv-abc",
        ]
    );

    let args_resume_with_cwd = build_agy_args(
        &AgyCliMode::Resume {
            session_id: " conv-xyz ".to_string(),
            cwd: Some(" /tmp/ws ".to_string()),
        },
        "Line 1\nLine 2",
        false,
    );
    assert_eq!(
        args_resume_with_cwd,
        vec![
            "-p=Line 1\nLine 2",
            "--output-format",
            "stream-json",
            "--add-dir",
            "/tmp/ws",
            "--resume",
            "conv-xyz",
        ]
    );

    for args in [&args_new, &args_resume, &args_resume_with_cwd] {
        // `-p` must always have `=<prompt>` attached so it never swallows `--output-format`.
        assert!(!args.iter().any(|a| a == "-p"));
        assert!(args[0].starts_with("-p="));
        assert_eq!(&args[1..=2], &["--output-format", "stream-json"]);

        for forbidden in [
            "--model",
            "--settings",
            "--mode",
            "--profile",
            "--dangerously-skip-permissions",
        ] {
            assert!(
                !args
                    .iter()
                    .any(|a| a == forbidden || a.starts_with(&format!("{forbidden}=")))
            );
        }
    }

    let args_skip = build_agy_args(
        &AgyCliMode::New {
            cwd: Some("/Users/dev/flock".to_string()),
            project_id: None,
        },
        "Auto fix",
        true,
    );
    assert_eq!(
        args_skip,
        vec![
            "-p=Auto fix",
            "--output-format",
            "stream-json",
            "--mode",
            "auto",
            "--dangerously-skip-permissions",
            "--add-dir",
            "/Users/dev/flock",
        ]
    );
}

#[test]
fn agy_stream_parser_parses_real_ndjson_frames() {
    let mut parser = AgyStreamParser::new(
        "antigravity",
        "pending",
        Some("room-1".to_string()),
        Some("msg-1".to_string()),
    );

    let frames = [
        r#"{"type":"init","conversation_id":"conv-stream-42"}"#,
        r#"{"type":"step_update","step_type":"user_input","text_delta":"ignored echo"}"#,
        r#"{"type":"step_update","step_type":"agent_response","thinking_delta":"Analyzing repo...","text_delta":"Hello "}"#,
        r#"{"type":"step_update","step_type":"tool","step_index":2,"tool_info":{"call_id":"tc-1","name":"read_file","args":{"Path":"Cargo.toml"}}}"#,
        r#"{"type":"step_update","step_type":"tool","step_index":2,"tool_info":{"call_id":"tc-1","name":"read_file","output":"[workspace]"}}"#,
        r#"{"type":"step_update","step_type":"checkpoint","summary":"Checkpoint reached"}"#,
        r#"{"type":"step_update","subagent_info":{"name":"verifier","status":"running","task":"check tests"}}"#,
        r#"{"type":"step_update","step_type":"agent_response","text_delta":"world!"}"#,
        r#"{"type":"result","conversation_id":"conv-stream-42","status":"success","response":"Hello world!","usage":{"input_tokens":100,"output_tokens":20}}"#,
    ];

    let mut all_deltas = Vec::new();
    for line in frames {
        all_deltas.extend(parser.parse_line(line));
    }
    let summary = parser.finish();

    assert_eq!(summary.conversation_id.as_deref(), Some("conv-stream-42"));
    assert_eq!(summary.final_response.as_deref(), Some("Hello world!"));
    assert!(!summary.is_error);
    assert!(summary.usage.is_some());

    // Ensure user_input echo was NOT emitted
    assert!(!all_deltas.iter().any(|d| d.delta.contains("ignored echo")));
    assert!(all_deltas.iter().all(|d| d.session_id == "conv-stream-42"));

    assert!(all_deltas.iter().any(|d| d.kind == StreamDeltaKind::Thinking && d.delta == "Analyzing repo..."));
    assert!(all_deltas.iter().any(|d| d.kind == StreamDeltaKind::ToolCall && d.tool_name.as_deref() == Some("read_file")));
    assert!(all_deltas.iter().any(|d| d.kind == StreamDeltaKind::ToolResult && d.tool_output.as_deref() == Some("[workspace]")));
    assert!(all_deltas.iter().any(|d| d.kind == StreamDeltaKind::Status && d.delta.contains("Subagent verifier")));
}

// ============================================================================
// 2. Runtime Hook Lifecycle, Stop Fast-Drain & Wait-Inbox Tests
// ============================================================================

#[tokio::test]
async fn hook_lifecycle_tracks_state_and_stop_hook_drains_queued_messages() {
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let store = FlockStore::open_in_memory().unwrap();
    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .with_store(store)
        .without_system_agy_probe();
    let peer = make_peer(DispatchPreference::AppOnly);

    // 1. SessionStart registers session as Idle + opportunistically captures LS env
    let start_resp = adapter
        .handle_hook(
            "SessionStart",
            &AntigravityHookPayload {
                conversation_id: Some("conv-hook-1".to_string()),
                cwd: Some("/Users/dev/flock".to_string()),
                ..Default::default()
            },
            Some(AntigravityHookLsEnv {
                ls_address: "127.0.0.1:19999".to_string(),
                csrf_token: "secret-csrf".to_string(),
                project_id: Some("proj-1".to_string()),
            }),
        )
        .await
        .unwrap();
    assert_eq!(start_resp, AntigravityHookResponse::empty());
    assert_eq!(serde_json::to_string(&start_resp).unwrap(), "{}");
    assert!(adapter.is_session_idle(&peer, "conv-hook-1").await.unwrap());
    assert!(adapter.registry().has_ls_entry().await);

    // 2. PreInvocation transitions session to Busy
    let pre_resp = adapter
        .handle_hook(
            "PreInvocation",
            &AntigravityHookPayload {
                conversation_id: Some("conv-hook-1".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(pre_resp, AntigravityHookResponse::empty());
    assert!(!adapter.is_session_idle(&peer, "conv-hook-1").await.unwrap());

    // 3. Dispatching while hook turn is Busy queues for `Stop` hook drain
    let dispatch_res = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-42".to_string(),
            session_key: "conv-hook-1".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-hook-1".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m1", "room-42", "dsh", "Please check clippy")],
            caller_workspace: Some("/Users/dev/flock".to_string()),
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(dispatch_res.delivered);
    assert_eq!(dispatch_res.channel, "app_hook");

    // 4. Stop with continuationActive=true must NOT drain (prevents infinite continuation loop)
    let stop_guarded = adapter
        .handle_hook(
            "Stop",
            &AntigravityHookPayload {
                conversation_id: Some("conv-hook-1".to_string()),
                fully_idle: Some(false),
                continuation_active: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(stop_guarded, AntigravityHookResponse::empty());
    assert_eq!(adapter.inbox().pending_count("conv-hook-1").await, 1);

    // 5. Stop with continuationActive=false drains queued messages and returns decision="continue"
    let stop_continue = adapter
        .handle_hook(
            "Stop",
            &AntigravityHookPayload {
                conversation_id: Some("conv-hook-1".to_string()),
                fully_idle: Some(true),
                continuation_active: Some(false),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(stop_continue.decision.as_deref(), Some("continue"));
    let reason = stop_continue.reason.unwrap();
    assert!(reason.contains("Please check clippy"));
    assert!(reason.contains("room-42"));
    assert_eq!(adapter.inbox().pending_count("conv-hook-1").await, 0);

    // 6. Next Stop with empty inbox transitions cleanly to Idle and emits {}
    let stop_idle = adapter
        .handle_hook(
            "Stop",
            &AntigravityHookPayload {
                conversation_id: Some("conv-hook-1".to_string()),
                fully_idle: Some(true),
                continuation_active: Some(false),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(stop_idle, AntigravityHookResponse::empty());
    assert!(adapter.is_session_idle(&peer, "conv-hook-1").await.unwrap());
}

// ============================================================================
// 3. Runtime `list_sessions` Merge + Connect-JSON LS RPC + Reliable Dispatch
// ============================================================================

#[tokio::test]
async fn list_sessions_merges_all_sources_and_create_conversation_resolves_project_id() {
    let captured_create: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured_create);

    let mock_ls = Router::new()
        .route(
            "/product.v1.ConversationService/ListConversations",
            post(|| async {
                Json(json!({
                    "conversations": [
                        {
                            "id": "conv-ls-1",
                            "annotations": { "title": "LS Live Title" },
                            "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-08T10:30:00Z" }
                        }
                    ]
                }))
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |Json(body): Json<Value>| {
                let captured = Arc::clone(&captured_clone);
                async move {
                    *captured.lock().unwrap() = Some(body);
                    Json(json!({ "conversation": { "id": "conv-created-99" } }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_ls).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini = home.join(".gemini");
    let layout = AntigravityLayout::from_roots(&home, &gemini);
    create_mock_summaries_db(&gemini.join("antigravity").join("conversation_summaries.db"));

    // Write project file matching `/Users/dev/flock`
    fs::create_dir_all(layout.projects_dir()).unwrap();
    fs::write(
        layout.projects_dir().join("proj-flock.json"),
        json!({
            "id": "proj-flock-id",
            "projectResources": [{ "workspaceUri": "file:///Users/dev/flock" }]
        })
        .to_string(),
    )
    .unwrap();

    let store = FlockStore::open_in_memory().unwrap();
    store
        .upsert_session(&SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: "conv-store-only".to_string(),
            title: Some("Store Fallback".to_string()),
            workspace_path: Some("/Users/dev/other".to_string()),
            run_state: RunState::Offline,
            updated_at: 1_700_000_000,
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .with_store(store)
        .without_system_agy_probe();
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-ls-1".to_string(),
            ls_address: format!("127.0.0.1:{}", ls_addr.port()),
            csrf_token: "test-csrf".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    let peer = make_peer(DispatchPreference::AppOnly);
    let sessions = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();

    // Contains merged sessions from LS, summaries_db, and store fallback
    let ls_sess = sessions.iter().find(|s| s.session_id == "conv-ls-1").unwrap();
    assert_eq!(ls_sess.run_state, RunState::Busy);
    assert_eq!(ls_sess.workspace_path.as_deref(), Some("/Users/dev/flock")); // enriched from summaries_db!
    assert!(sessions.iter().any(|s| s.session_id == "conv-db-1"));
    assert!(sessions.iter().any(|s| s.session_id == "conv-store-only"));

    // Workspace filter works cleanly
    let filtered = adapter
        .list_sessions(
            &peer,
            &SessionFilter {
                workspace_path: Some("/Users/dev/flock".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(filtered.len(), 2);

    // 1. Unlistened Existing session under AppOnly MUST NOT falsely return delivered=true!
    let unlistened = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-1".to_string(),
            session_key: "conv-idle-unlistened".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-idle-unlistened".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m2", "room-1", "human", "Hello?")],
            caller_workspace: Some("/Users/dev/flock".to_string()),
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!unlistened.delivered, "unlistened Existing session must never falsely mark Delivered");
    assert!(unlistened.defer_reason.is_some());

    // 2. New session calls CreateConversation with resolved `projectId` and NEVER sends `model`
    let created = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-1".to_string(),
            session_key: "__new__".to_string(),
            strategy: SessionStrategy::New {
                title: Some("New Task".to_string()),
                cwd: Some("/Users/dev/flock/crates".to_string()),
            },
            messages: vec![make_msg("m3", "room-1", "human", "Start work")],
            caller_workspace: None,
            is_new_session: true,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(created.delivered);
    assert_eq!(created.channel, "app_ls");
    assert_eq!(created.actual_session_id, "conv-created-99");

    let sent_payload = captured_create.lock().unwrap().clone().unwrap();
    assert_eq!(
        sent_payload.get("projectId").and_then(Value::as_str),
        Some("proj-flock-id")
    );
    assert!(sent_payload.get("model").is_none(), "Zero-Interference: CreateConversation must never set model");
}

// ============================================================================
// 4. `AppFirst` CLI Fallback, `CliOnly`, Tailer `("MODEL","GENERIC")`, and HTTP Router
// ============================================================================

#[cfg(unix)]
#[tokio::test]
async fn dispatch_falls_back_to_agy_cli_when_app_first_and_unlistened() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let mock_agy = tmp.path().join("agy");
    let captured_args_path = tmp.path().join("captured_args.txt");
    fs::write(
        &mock_agy,
        format!(
            "#!/bin/sh\nprintf '%s\\000' \"$@\" > \"{}\"\n",
            captured_args_path.display()
        ) + r#"echo '{"type":"init","conversation_id":"conv-cli-77"}'
echo '{"type":"step_update","step_type":"agent_response","thinking_delta":"thinking...","text_delta":"CLI reply OK"}'
echo '{"type":"result","conversation_id":"conv-cli-77","status":"success","response":"CLI reply OK"}'
"#,
    )
    .unwrap();
    fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let (ui_tx, mut ui_rx) = broadcast::channel(32);
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .with_ui_tx(ui_tx)
        .with_agy_binary(mock_agy);

    let peer = make_peer(DispatchPreference::AppFirst);
    assert!(adapter.is_online(&peer).await);

    // Unlistened Existing session falls back to `agy` CLI under `AppFirst`
    let res = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-cli".to_string(),
            session_key: "conv-existing-cli".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-existing-cli".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-cli", "room-cli", "human", "Ping CLI")],
            caller_workspace: Some(tmp.path().display().to_string()),
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(res.delivered);
    assert_eq!(res.channel, "cli");
    assert_eq!(res.actual_session_id, "conv-cli-77");
    assert_eq!(res.direct_reply.as_deref(), Some("CLI reply OK"));

    let captured_raw = fs::read_to_string(&captured_args_path).unwrap();
    let captured_args: Vec<&str> = captured_raw
        .strip_suffix('\0')
        .unwrap_or(&captured_raw)
        .split('\0')
        .collect();
    assert!(
        captured_args
            .first()
            .is_some_and(|arg| arg.starts_with("-p=") && arg.contains("Ping CLI")),
        "expected attached -p=<prompt>, got {captured_args:?}"
    );
    assert!(!captured_args.contains(&"-p"));
    assert_eq!(&captured_args[1..=2], &["--output-format", "stream-json"]);
    assert!(
        captured_args
            .windows(2)
            .any(|w| w == ["--add-dir", tmp.path().to_str().unwrap()])
    );
    assert!(
        captured_args
            .windows(2)
            .any(|w| w == ["--resume", "conv-existing-cli"])
    );

    let mut saw_thinking = false;
    let mut saw_text = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if let WsUiEvent::StreamDelta(p) = ev {
            if p.kind == StreamDeltaKind::Thinking {
                saw_thinking = true;
            }
            if p.kind == StreamDeltaKind::Text && p.delta == "CLI reply OK" {
                saw_text = true;
            }
        }
    }
    assert!(saw_thinking && saw_text);
}

#[tokio::test]
async fn tailer_streams_model_generic_tool_results_and_stops_on_outbound_message() {
    let tmp = TempDir::new().unwrap();
    let transcript = tmp.path().join("transcript.jsonl");
    fs::write(&transcript, "").unwrap();

    let (ui_tx, mut ui_rx) = broadcast::channel(32);
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .with_ui_tx(ui_tx.clone())
        .without_system_agy_probe();

    adapter
        .tailer()
        .start_tail_at_path(
            ui_tx,
            "antigravity".to_string(),
            "conv-tail-gen".to_string(),
            "room-9".to_string(),
            "msg-9".to_string(),
            transcript.clone(),
            true,
        )
        .await;
    assert!(adapter.tailer().is_tailing("conv-tail-gen").await);

    {
        let mut f = fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        writeln!(
            f,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"Check","tool_calls":[{{"id":"c1","name":"read_file","args":{{"Path":"a.rs"}}}}]}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":2,"source":"MODEL","type":"GENERIC","call_id":"c1","name":"read_file","content":"fn main() {{}}"}}"#
        )
        .unwrap();
        f.flush().unwrap();
    }

    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && received.len() < 3 {
        if let Ok(Ok(WsUiEvent::StreamDelta(p))) =
            tokio::time::timeout(Duration::from_millis(500), ui_rx.recv()).await
        {
            received.push(p);
        }
    }

    assert_eq!(received.len(), 3);
    assert_eq!(received[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(received[1].kind, StreamDeltaKind::ToolCall);
    assert_eq!(received[2].kind, StreamDeltaKind::ToolResult);
    assert_eq!(received[2].tool_output.as_deref(), Some("fn main() {}"));

    let mut outbound = make_msg("m-out", "room-9", "antigravity", "Done");
    outbound.from_session = Some("conv-tail-gen".to_string());
    adapter.on_outbound_message("antigravity", &outbound).await;
    assert!(!adapter.tailer().is_tailing("conv-tail-gen").await);
}

#[tokio::test]
async fn http_routes_serve_register_env_wait_inbox_and_hook() {
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe(),
    );
    let app = router(Arc::clone(&adapter));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", addr.port());

    // 1. POST /register-env
    let reg_resp = client
        .post(format!("{base}/register-env"))
        .json(&RegisterAntigravityEnvRequest {
            conversation_id: "conv-http-1".to_string(),
            ls_address: "127.0.0.1:50000".to_string(),
            csrf_token: "tok-123".to_string(),
            project_id: None,
        })
        .send()
        .await
        .unwrap();
    assert!(reg_resp.status().is_success());

    // 2. POST /hook (SessionStart)
    let hook_resp: AntigravityHookResponse = client
        .post(format!("{base}/hook"))
        .json(&AntigravityHookRequest {
            event: "SessionStart".to_string(),
            payload: AntigravityHookPayload {
                conversation_id: Some("conv-http-1".to_string()),
                cwd: Some("/Users/dev/flock".to_string()),
                ..Default::default()
            },
            ls_env: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hook_resp, AntigravityHookResponse::empty());

    // 3. GET /wait-inbox woken by `dispatch`
    let client_wait = client.clone();
    let wait_url = format!("{base}/wait-inbox?session=conv-http-1&timeout_secs=5");
    let wait_task = tokio::spawn(async move {
        client_wait
            .get(&wait_url)
            .send()
            .await
            .unwrap()
            .json::<WaitInboxResponse>()
            .await
            .unwrap()
    });

    // Give waiter a moment to register
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.inbox().has_waiter("conv-http-1").await && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(adapter.inbox().has_waiter("conv-http-1").await);

    let peer = make_peer(DispatchPreference::AppOnly);
    let resolved = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "room-http".to_string(),
                caller_workspace: Some("/Users/dev/flock".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(resolved.as_deref(), Some("conv-http-1"));

    let disp = adapter
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "room-http".to_string(),
            session_key: "conv-http-1".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-http-1".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-http", "room-http", "dsh", "Wake up!")],
            caller_workspace: Some("/Users/dev/flock".to_string()),
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(disp.delivered);
    assert_eq!(disp.channel, "app_inbox");

    let inbox_resp = wait_task.await.unwrap();
    assert!(!inbox_resp.timed_out);
    assert_eq!(inbox_resp.messages.len(), 1);
    assert_eq!(inbox_resp.messages[0].content, "Wake up!");
}

#[tokio::test]
async fn csrf_tokens_are_redacted_and_cli_only_preference_enforced() {
    let req = RegisterAntigravityEnvRequest {
        conversation_id: "c1".to_string(),
        ls_address: "127.0.0.1:1234".to_string(),
        csrf_token: "super-secret-csrf".to_string(),
        project_id: None,
    };
    let dbg = format!("{req:?}");
    assert!(!dbg.contains("super-secret-csrf"));
    assert!(dbg.contains("[REDACTED]"));

    let hook_env = AntigravityHookLsEnv {
        ls_address: "127.0.0.1:1234".to_string(),
        csrf_token: "another-secret".to_string(),
        project_id: None,
    };
    assert!(!format!("{hook_env:?}").contains("another-secret"));

    // CliOnly without agy binary reports offline & defers cleanly even if LS env is registered
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe();
    adapter.register_env(req).await.unwrap();

    let cli_only_peer = make_peer(DispatchPreference::CliOnly);
    assert!(!adapter.is_online(&cli_only_peer).await);
    let outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer: cli_only_peer,
            room_id: "room-1".to_string(),
            session_key: "c1".to_string(),
            strategy: SessionStrategy::Auto,
            messages: vec![make_msg("m1", "room-1", "human", "hi")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!outcome.delivered);
    assert_eq!(outcome.channel, "cli");
    assert!(outcome.defer_reason.is_some());
}

#[tokio::test]
async fn wait_for_messages_drop_clears_waiter_immediately_without_leak() {
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = Arc::new(AntigravityRuntimeAdapter::with_layout(layout));

    let adapter_wait = Arc::clone(&adapter);
    let handle = tokio::spawn(async move {
        adapter_wait
            .inbox()
            .wait_for_messages("conv-cancel-1", 60)
            .await
    });

    // Wait until waiter is registered
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.inbox().has_waiter("conv-cancel-1").await && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(adapter.inbox().has_waiter("conv-cancel-1").await);

    // Abort/drop the future mid-await -> RAII Drop guard must decrement immediately
    handle.abort();
    let _ = handle.await;

    assert!(
        !adapter.inbox().has_waiter("conv-cancel-1").await,
        "cancelled wait_for_messages must not leak active_waiters"
    );
    assert!(adapter.inbox().waiter_session_ids().await.is_empty());
}

#[tokio::test]
async fn wait_inbox_when_already_idle_registers_waiter_before_notifying_queue_and_syncs_live_state()
{
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let store = FlockStore::open_in_memory().unwrap();
    let queue_notify = Arc::new(tokio::sync::Notify::new());

    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout)
            .with_store(store)
            .with_queue_notify(Arc::clone(&queue_notify)),
    );

    // Case 1: Session is ALREADY Idle (normal state after SessionStart/Stop).
    adapter
        .handle_hook(
            "SessionStart",
            &AntigravityHookPayload {
                conversation_id: Some("conv-already-idle".to_string()),
                cwd: Some("/Users/dev/flock".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    // Consume the permit from SessionStart so we only observe wait_inbox's notification.
    let _ = tokio::time::timeout(Duration::from_millis(20), queue_notify.notified()).await;

    let adapter_q = Arc::clone(&adapter);
    let notify_q = Arc::clone(&queue_notify);
    let queue_worker = tokio::spawn(async move {
        // Must be woken unconditionally even though the session was already Idle!
        tokio::time::timeout(Duration::from_secs(2), notify_q.notified())
            .await
            .expect("wait_inbox must notify queue even when session is already Idle");

        // At the moment queue wakes, waiter MUST already be registered!
        assert!(
            adapter_q.inbox().has_waiter("conv-already-idle").await,
            "waiter must be registered BEFORE notify_queue fires"
        );

        // Immediately push a message -> must wake waiter without lost-wakeup race!
        adapter_q
            .inbox()
            .push_messages(
                "conv-already-idle",
                vec![make_msg("m-fast", "room-1", "dsh", "No lost wakeup!")],
            )
            .await;
    });

    // Yield once so queue_worker is parked on notified()
    tokio::task::yield_now().await;

    let resp = tokio::time::timeout(
        Duration::from_secs(2),
        adapter.wait_inbox("conv-already-idle", 30),
    )
    .await
    .expect("wait_inbox must wake immediately without hanging for timeout")
    .unwrap();
    queue_worker.await.unwrap();

    assert!(!resp.timed_out);
    assert_eq!(resp.messages.len(), 1);
    assert_eq!(resp.messages[0].content, "No lost wakeup!");
    assert!(!adapter.inbox().has_waiter("conv-already-idle").await);

    // Case 2: Session was Busy in live_sessions -> wait_inbox must sync live_sessions back to Idle!
    adapter
        .handle_hook(
            "PreInvocation",
            &AntigravityHookPayload {
                conversation_id: Some("conv-was-busy".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        adapter
            .registry()
            .get_live_session("conv-was-busy")
            .await
            .unwrap()
            .run_state,
        RunState::Busy
    );

    let adapter_q2 = Arc::clone(&adapter);
    let notify_q2 = Arc::clone(&queue_notify);
    let worker2 = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(2), notify_q2.notified())
            .await
            .expect("wait_inbox must notify queue");
        assert!(adapter_q2.inbox().has_waiter("conv-was-busy").await);
        assert_eq!(
            adapter_q2
                .registry()
                .get_live_session("conv-was-busy")
                .await
                .unwrap()
                .run_state,
            RunState::Idle,
            "live_sessions must be synced to Idle before notifying queue"
        );
        adapter_q2
            .inbox()
            .push_messages(
                "conv-was-busy",
                vec![make_msg("m-busy-sync", "room-1", "human", "Synced Idle")],
            )
            .await;
    });
    tokio::task::yield_now().await;

    let resp2 = tokio::time::timeout(
        Duration::from_secs(2),
        adapter.wait_inbox("conv-was-busy", 30),
    )
    .await
    .expect("wait_inbox must return quickly")
    .unwrap();
    worker2.await.unwrap();
    assert!(!resp2.timed_out);
    assert_eq!(resp2.messages[0].content, "Synced Idle");
}

#[cfg(unix)]
#[tokio::test]
async fn app_only_session_parks_waiting_idle_and_never_falls_back_to_agy_resume() {
    use rusqlite::Connection;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini = tmp.path().join("gemini");
    let layout = AntigravityLayout::from_roots(home, gemini.clone());

    let seed_db = |dir_name: &str, ids: &[&str]| {
        let db_path = gemini.join(dir_name).join("conversation_summaries.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
            [],
        )
        .unwrap();
        for id in ids {
            conn.execute(
                "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
                [id],
            )
            .unwrap();
        }
    };
    seed_db("antigravity", &["conv-desktop-only", "conv-cli-mirrored"]);
    seed_db("antigravity-cli", &["conv-cli-mirrored"]);

    let mock_agy = tmp.path().join("agy");
    let marker_path = tmp.path().join("agy_invoked.txt");
    fs::write(
        &mock_agy,
        format!(
            "#!/bin/sh\necho \"$*\" > \"{}\"\necho '{{\"type\":\"result\",\"conversation_id\":\"conv-cli-mirrored\",\"status\":\"success\",\"response\":\"CLI OK\"}}'\n",
            marker_path.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout)
            .without_system_agy_probe()
            .with_agy_binary(mock_agy),
    );
    let peer = make_peer(DispatchPreference::AppFirst);

    // 1. Desktop App-only session without waiter reports NOT idle so queue keeps it WaitingIdle.
    assert!(!adapter.is_session_idle(&peer, "conv-desktop-only").await.unwrap());

    // 2. Direct dispatch defers cleanly without invoking `agy --resume`.
    let deferred = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-desktop".to_string(),
            session_key: "conv-desktop-only".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-desktop-only".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-d1", "room-desktop", "chatgpt", "Check this")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!deferred.delivered);
    assert_eq!(deferred.channel, "app");
    assert!(deferred.defer_reason.as_deref().unwrap_or("").contains("agy CLI cannot resume"));
    assert!(!marker_path.exists(), "agy must NOT be spawned for Desktop App-only sessions");

    // 3. When wait_inbox attaches, is_session_idle becomes true and dispatch delivers via app_inbox.
    let adapter_wait = Arc::clone(&adapter);
    let wait_task = tokio::spawn(async move { adapter_wait.wait_inbox("conv-desktop-only", 5).await.unwrap() });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.inbox().has_waiter("conv-desktop-only").await && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(adapter.is_session_idle(&peer, "conv-desktop-only").await.unwrap());
    let delivered = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-desktop".to_string(),
            session_key: "conv-desktop-only".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-desktop-only".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-d2", "room-desktop", "chatgpt", "Delivered on wake")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(delivered.delivered);
    assert_eq!(delivered.channel, "app_inbox");
    let waited = wait_task.await.unwrap();
    assert_eq!(waited.messages[0].content, "Delivered on wake");
    assert!(!marker_path.exists());

    // 4. CLI-resumable session (present in antigravity-cli) still falls back to `agy --resume`.
    assert!(adapter.is_session_idle(&peer, "conv-cli-mirrored").await.unwrap());
    let cli_res = adapter
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "room-cli".to_string(),
            session_key: "conv-cli-mirrored".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-cli-mirrored".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-c1", "room-cli", "human", "Resume CLI")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(cli_res.delivered);
    assert_eq!(cli_res.channel, "cli");
    assert!(marker_path.exists(), "agy must be invoked for CLI-resumable sessions");
}

#[tokio::test]
async fn inbox_remove_messages_by_id_dedupes_targeted_and_global_queues() {
    let adapter = AntigravityRuntimeAdapter::new();
    let inbox = adapter.inbox();
    inbox
        .push_messages(
            "conv-1",
            vec![
                make_msg("m1", "r1", "dsh", "one"),
                make_msg("m2", "r1", "dsh", "two"),
            ],
        )
        .await;
    inbox
        .push_messages("conv-2", vec![make_msg("m1", "r1", "dsh", "one")])
        .await;

    // Targeted removal only touches conv-1
    inbox
        .remove_messages_by_id(Some("conv-1"), &[String::from("m1")])
        .await;
    let drained1 = inbox.try_drain_nonblocking("conv-1").await;
    assert_eq!(drained1.len(), 1);
    assert_eq!(drained1[0].id, "m2");

    // Global removal cleans conv-2
    inbox
        .remove_messages_by_id(None, &[String::from("m1")])
        .await;
    assert!(inbox.try_drain_nonblocking("conv-2").await.is_empty());
}

// ============================================================================
// 5. Daemon `hub_<port>.json` LS Auto-Discovery & Restart Self-Healing Tests
// ============================================================================

async fn spawn_mock_antigravity_ls(
    expected_csrf: &'static str,
    created_conv_id: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    use axum::http::{HeaderMap, StatusCode};
    let app = Router::new()
        .route(
            "/product.v1.ConversationService/ListConversations",
            post(move |headers: HeaderMap, Json(_body): Json<Value>| async move {
                let csrf = headers
                    .get("x-antigravity-csrf-token")
                    .and_then(|v| v.to_str().ok());
                if csrf != Some(expected_csrf) {
                    return (StatusCode::FORBIDDEN, Json(json!({"error": "bad csrf"})));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "conversations": [
                            {
                                "id": "conv-live-from-daemon",
                                "annotations": {"title": "Live Daemon Conv"},
                                "state": {"runState": "RUN_STATE_IDLE"}
                            }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |headers: HeaderMap, Json(_body): Json<Value>| async move {
                let csrf = headers
                    .get("x-antigravity-csrf-token")
                    .and_then(|v| v.to_str().ok());
                if csrf != Some(expected_csrf) {
                    return (StatusCode::FORBIDDEN, Json(json!({"error": "bad csrf"})));
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "conversation": {"id": created_conv_id}
                    })),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, handle)
}

#[tokio::test]
async fn new_session_auto_discovers_live_daemon_hub_and_skips_stale_hubs() {
    let (live_port, server_handle) =
        spawn_mock_antigravity_ls("csrf-live-daemon", "conv-auto-discovered").await;
    // Reserve & immediately close a port so we have a guaranteed dead loopback port.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);

    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let daemon_dir = layout.gemini_home.join("antigravity").join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();

    // Write a stale hub file with wrong/dead port + a valid live hub file.
    fs::write(
        daemon_dir.join(format!("hub_{dead_port}.json")),
        json!({
            "pid": 999999,
            "httpPort": dead_port,
            "lsVersion": "2.33.0",
            "csrfToken": "csrf-stale-dead"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        daemon_dir.join(format!("hub_{live_port}.json")),
        json!({
            "pid": 12345,
            "httpPort": live_port,
            "lsVersion": "2.42.0",
            "subclientType": "hub",
            "csrfToken": "csrf-live-daemon"
        })
        .to_string(),
    )
    .unwrap();

    // Verify CSRF redaction on DaemonHubCandidate Debug output.
    let cands = layout.discover_daemon_hub_candidates();
    assert_eq!(cands.len(), 2);
    let dbg = format!("{cands:?}");
    assert!(!dbg.contains("csrf-live-daemon"));
    assert!(!dbg.contains("csrf-stale-dead"));
    assert!(dbg.contains("[REDACTED]"));

    // No in-memory register_env call, no agy CLI binary — matches Windows after flockd restart!
    let adapter = AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe();
    let peer = make_peer(DispatchPreference::AppFirst);

    // is_online auto-discovers the live daemon hub even before any hook fires.
    assert!(adapter.is_online(&peer).await);
    assert!(adapter.registry().has_ls_entry().await);

    // New-session dispatch succeeds via discovered LS without manual register-env or agy CLI.
    let outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-win-muse".to_string(),
            session_key: "new:room-win-muse".to_string(),
            strategy: SessionStrategy::New {
                title: Some("Muse Test".to_string()),
                cwd: Some("c:/Users/cc/Desktop/flock".to_string()),
            },
            messages: vec![make_msg("m-muse-1", "room-win-muse", "remote:muse:muse", "hello")],
            caller_workspace: None,
            is_new_session: true,
            timeout_secs: None,
        })
        .await
        .unwrap();

    assert!(outcome.delivered);
    assert_eq!(outcome.channel, "app_ls");
    assert_eq!(outcome.actual_session_id, "conv-auto-discovered");

    server_handle.abort();
}

#[tokio::test]
async fn hook_without_ls_env_auto_discovers_daemon_hub_and_dispatch_self_heals_after_ls_restart() {
    let (port_v1, server_v1) = spawn_mock_antigravity_ls("csrf-v1", "conv-v1").await;

    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let daemon_dir = layout.gemini_home.join("antigravity").join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    fs::write(
        daemon_dir.join(format!("hub_{port_v1}.json")),
        json!({
            "pid": 1111,
            "httpPort": port_v1,
            "lsVersion": "2.42.0",
            "subclientType": "hub",
            "csrfToken": "csrf-v1"
        })
        .to_string(),
    )
    .unwrap();

    let adapter = AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe();
    let peer = make_peer(DispatchPreference::AppFirst);

    // 1. Real-world Antigravity Desktop hook passes `ls_env: None`; hook should auto-discover LS v1.
    let hook_resp = adapter
        .handle_hook(
            "SessionStart",
            &AntigravityHookPayload {
                conversation_id: Some("conv-win-1".to_string()),
                cwd: Some("c:/Users/cc/Desktop/flock".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(hook_resp, AntigravityHookResponse::empty());
    let entry_v1 = adapter
        .registry()
        .any_ls_entry()
        .await
        .expect("hook should auto-discover live daemon hub LS");
    assert_eq!(entry_v1.ls_address, format!("127.0.0.1:{port_v1}"));

    // 2. Simulate Antigravity Desktop restarting onto a new random port (v1 dies, v2 starts).
    server_v1.abort();
    let (port_v2, server_v2) = spawn_mock_antigravity_ls("csrf-v2", "conv-after-restart").await;
    fs::write(
        daemon_dir.join(format!("hub_{port_v2}.json")),
        json!({
            "pid": 2222,
            "httpPort": port_v2,
            "lsVersion": "2.42.1",
            "subclientType": "hub",
            "csrfToken": "csrf-v2"
        })
        .to_string(),
    )
    .unwrap();

    // 3. Dispatch hits stale v1, evicts it, auto-discovers v2, and succeeds seamlessly!
    let outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "room-restart".to_string(),
            session_key: "new:room-restart".to_string(),
            strategy: SessionStrategy::New {
                title: Some("After Restart".to_string()),
                cwd: None,
            },
            messages: vec![make_msg("m-2", "room-restart", "human", "retry me")],
            caller_workspace: None,
            is_new_session: true,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(outcome.delivered);
    assert_eq!(outcome.channel, "app_ls");
    assert_eq!(outcome.actual_session_id, "conv-after-restart");

    let entry_v2 = adapter.registry().any_ls_entry().await.unwrap();
    assert_eq!(entry_v2.ls_address, format!("127.0.0.1:{port_v2}"));

    server_v2.abort();
}

fn auto_ctx(ws: Option<&str>) -> AdapterRoutingContext {
    AdapterRoutingContext {
        room_id: "room-auto".to_string(),
        caller_workspace: ws.map(str::to_string),
        strategy: SessionStrategy::Auto,
    }
}

fn peer_with_new_session(allow_new_session: bool) -> PeerProfile {
    let mut peer = make_peer(DispatchPreference::AppFirst);
    peer.permissions.allow_new_session = allow_new_session;
    peer
}

#[tokio::test]
async fn auto_session_never_hijacks_unrelated_live_session_when_new_session_allowed() {
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe();
    adapter
        .registry()
        .upsert_live_session(
            "conv-a",
            Some("/work/repo-a".to_string()),
            None,
            RunState::Idle,
            None,
            "SessionStart",
        )
        .await;

    let allow = peer_with_new_session(true);
    let deny = peer_with_new_session(false);

    // Matching workspace -> resolves the live session regardless of allow_new_session.
    for peer in [&allow, &deny] {
        let r = adapter
            .resolve_auto_session(peer, &auto_ctx(Some("/work/repo-a")))
            .await
            .unwrap();
        assert_eq!(r.as_deref(), Some("conv-a"));
    }

    // caller_workspace: None + allow_new_session=true -> start a new session.
    let r = adapter
        .resolve_auto_session(&allow, &auto_ctx(None))
        .await
        .unwrap();
    assert_eq!(r, None);

    // caller_workspace: None + allow_new_session=false -> fall back to the Idle session.
    let r = adapter
        .resolve_auto_session(&deny, &auto_ctx(None))
        .await
        .unwrap();
    assert_eq!(r.as_deref(), Some("conv-a"));

    // Other workspace + allow_new_session=true -> no cross-workspace hijack.
    let r = adapter
        .resolve_auto_session(&allow, &auto_ctx(Some("/work/other")))
        .await
        .unwrap();
    assert_eq!(r, None);

    // Other workspace + allow_new_session=false -> falls back to the Idle session.
    let r = adapter
        .resolve_auto_session(&deny, &auto_ctx(Some("/work/other")))
        .await
        .unwrap();
    assert_eq!(r.as_deref(), Some("conv-a"));
}

#[tokio::test]
async fn auto_session_still_prefers_active_waiter_even_for_other_workspace() {
    let tmp = TempDir::new().unwrap();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = Arc::new(AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe());
    adapter
        .registry()
        .upsert_live_session(
            "conv-waiter",
            Some("/work/repo-w".to_string()),
            None,
            RunState::Idle,
            None,
            "SessionStart",
        )
        .await;

    let waiter_adapter = Arc::clone(&adapter);
    let wait_task = tokio::spawn(async move {
        waiter_adapter
            .inbox()
            .wait_for_messages("conv-waiter", 5)
            .await
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.inbox().has_waiter("conv-waiter").await && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(adapter.inbox().has_waiter("conv-waiter").await);

    let allow = peer_with_new_session(true);
    for ws in [None, Some("/work/repo-w"), Some("/work/other")] {
        let r = adapter
            .resolve_auto_session(&allow, &auto_ctx(ws))
            .await
            .unwrap();
        assert_eq!(r.as_deref(), Some("conv-waiter"), "ws={ws:?}");
    }

    wait_task.abort();
}

#[tokio::test]
async fn stop_hook_flushes_final_assistant_reply_only_for_flock_tracked_turns() {
    let tmp = TempDir::new().unwrap();
    let transcript = tmp.path().join("transcript.jsonl");
    fs::write(&transcript, "").unwrap();

    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::unbounded_channel();
    let layout = AntigravityLayout::from_roots(tmp.path().join("home"), tmp.path().join("gemini"));
    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .with_turn_reply_tx(reply_tx)
        .without_system_agy_probe();

    // Non-Flock local conversation: Stop must emit NOTHING.
    let _ = adapter
        .handle_hook(
            "Stop",
            &AntigravityHookPayload {
                conversation_id: Some("conv-local-private".to_string()),
                fully_idle: Some(true),
                continuation_active: Some(false),
                transcript_path: Some(transcript.to_string_lossy().to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(reply_rx.try_recv().is_err());

    // Flock-tracked turn: start tailing without ui_tx (verifying reply fallback works standalone).
    adapter
        .tailer()
        .start_tail_with_reply_tracking(
            None,
            "antigravity".to_string(),
            "conv-flock-gui".to_string(),
            "room-muse-1".to_string(),
            "msg-in-1".to_string(),
            "remote:muse:muse".to_string(),
            1,
            123456,
            transcript.clone(),
            true,
        )
        .await;

    // Append thinking, tool call/result, and final assistant text immediately before Stop
    // (no sleep — verifies Stop synchronously flushes transcript.jsonl with zero poll race).
    {
        let mut f = fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        writeln!(
            f,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"Secret internal reasoning","tool_calls":[{{"id":"c1","name":"read_file","args":{{"Path":"a.rs"}}}}]}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":2,"source":"MODEL","type":"GENERIC","call_id":"c1","name":"read_file","content":"internal file text"}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"More thought","content":"  Mac GUI fallback OK  "}}"#
        )
        .unwrap();
        f.flush().unwrap();
    }

    let _ = adapter
        .handle_hook(
            "Stop",
            &AntigravityHookPayload {
                conversation_id: Some("conv-flock-gui".to_string()),
                fully_idle: Some(true),
                continuation_active: Some(false),
                transcript_path: Some(transcript.to_string_lossy().to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    let reply = reply_rx
        .try_recv()
        .expect("Stop hook must emit flushed final assistant reply");
    assert_eq!(reply.peer_id, "antigravity");
    assert_eq!(reply.session_id, "conv-flock-gui");
    assert_eq!(reply.room_id, "room-muse-1");
    assert_eq!(reply.reply_to, "msg-in-1");
    assert_eq!(reply.source_from_peer, "remote:muse:muse");
    assert_eq!(reply.source_hop_count, 1);
    assert_eq!(reply.dispatch_started_at, 123456);
    assert_eq!(reply.content, "Mac GUI fallback OK");
    assert!(!adapter.tailer().is_tailing("conv-flock-gui").await);
}

#[tokio::test]
async fn stale_hook_busy_reconciles_to_idle_and_stalled_detects_stuck_running() {
    let dir = tempfile::TempDir::new().unwrap();
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: dir.path().join(".gemini"),
    };
    let old_ts = "2026-01-01T00:00:00Z";
    let fresh_ts = chrono::Utc::now().to_rfc3339();
    let fresh_clone = fresh_ts.clone();

    let ls_app = axum::Router::new()
        .route(
            "/product.v1.ConversationService/ListConversations",
            axum::routing::post({
                let ft = fresh_clone.clone();
                move || {
                    let ft = ft.clone();
                    async move {
                        axum::Json(serde_json::json!({
                            "conversations": [
                                {
                                    "id": "conv-reconcile",
                                    "annotations": { "title": "Reconcile" },
                                    "state": { "runState": "RUN_STATE_IDLE", "updateTime": ft }
                                },
                                {
                                    "id": "conv-stuck",
                                    "annotations": { "title": "Stuck" },
                                    "state": { "runState": "RUN_STATE_RUNNING", "updateTime": old_ts }
                                }
                            ]
                        }))
                    }
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            axum::routing::post({
                let ft = fresh_clone.clone();
                move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let ft = ft.clone();
                    async move {
                        let cid = body["conversationId"].as_str().unwrap_or("");
                        let (rs, ut) = if cid == "conv-stuck" {
                            ("RUN_STATE_RUNNING", old_ts.to_string())
                        } else {
                            ("RUN_STATE_IDLE", ft)
                        };
                        axum::Json(serde_json::json!({
                            "conversation": {
                                "id": cid,
                                "annotations": { "title": cid },
                                "state": { "runState": rs, "updateTime": ut }
                            }
                        }))
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ls_app).await;
    });

    let adapter = AntigravityRuntimeAdapter::with_layout(layout);
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-reconcile".to_string(),
            ls_address: ls_addr.to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    // 1. Hook sets Busy; LS says RUN_STATE_IDLE with newer timestamp -> reconciles back to Idle.
    let _ = adapter
        .handle_hook(
            "PreInvocation",
            &AntigravityHookPayload {
                conversation_id: Some("conv-reconcile".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(adapter.registry().is_active_hook_turn("conv-reconcile").await);

    let peer = make_peer(DispatchPreference::AppFirst);
    let refreshed = adapter
        .refresh_session_states(&peer, &["conv-reconcile".to_string()])
        .await
        .unwrap();
    assert_eq!(refreshed[0].run_state, RunState::Idle);
    assert!(!refreshed[0].stalled);
    assert!(!adapter.registry().is_active_hook_turn("conv-reconcile").await);

    // 2. When LS reports RUN_STATE_RUNNING with a very old updateTime -> stalled=true.
    let listed = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    let stuck = listed
        .iter()
        .find(|s| s.session_id == "conv-stuck")
        .expect("conv-stuck present");
    assert_eq!(stuck.run_state, RunState::Busy);
    assert!(stuck.stalled);
    assert!(stuck.busy_since.is_some());
}

#[tokio::test]
async fn existing_fallback_to_new_opens_conversation_on_idle_app_only_session() {
    use rusqlite::Connection;

    let dir = tempfile::TempDir::new().unwrap();
    let gemini = dir.path().join(".gemini");
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: gemini.clone(),
    };
    let db_path = gemini.join("antigravity").join("conversation_summaries.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
        ["conv-app-only"],
    )
    .unwrap();
    drop(conn);

    let created_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cc = Arc::clone(&created_count);
    let ls_app = axum::Router::new().route(
        "/product.v1.ConversationService/CreateConversation",
        axum::routing::post(move || {
            let cc = Arc::clone(&cc);
            async move {
                cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::Json(serde_json::json!({
                    "conversation": { "id": "conv-new-fallback" }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ls_app).await;
    });

    let adapter = AntigravityRuntimeAdapter::with_layout(layout);
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-app-only".to_string(),
            ls_address: ls_addr.to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    let peer = make_peer(DispatchPreference::AppOnly);
    let reason = adapter
        .session_wait_reason(&peer, "conv-app-only")
        .await
        .expect("must explain app_only_no_waiter");
    assert!(reason.contains("app_only_no_waiter"), "got: {reason}");

    let strict_out = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "r1".to_string(),
            session_key: "conv-app-only".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-app-only".to_string(),
                fallback_to_new: false,
            },
            messages: vec![make_msg("m1", "r1", "dsh", "strict")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!strict_out.delivered);
    assert_eq!(created_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    let fallback_out = adapter
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "r1".to_string(),
            session_key: "conv-app-only".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-app-only".to_string(),
                fallback_to_new: true,
            },
            messages: vec![make_msg("m2", "r1", "dsh", "fallback")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(fallback_out.delivered);
    assert_eq!(fallback_out.actual_session_id, "conv-new-fallback");
    assert_eq!(created_count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn orphaned_stored_busy_session_missing_from_ls_reconciles_to_idle() {
    use axum::http::StatusCode;

    let dir = tempfile::TempDir::new().unwrap();
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: dir.path().join(".gemini"),
    };

    let ls_app = axum::Router::new().route(
        "/product.v1.ConversationService/GetConversation",
        axum::routing::post(|| async {
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({ "error": "not found" })),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ls_app).await;
    });

    let store = FlockStore::open_in_memory().unwrap();
    let peer = make_peer(DispatchPreference::AppFirst);
    let original_updated_at = flock_core::now_unix_secs() - 3600;
    store
        .upsert_session(&SessionRef {
            peer_id: peer.id.clone(),
            session_id: "conv-orphan-busy".to_string(),
            title: Some("Orphan Busy".to_string()),
            workspace_path: Some("/tmp/ws".to_string()),
            run_state: RunState::Busy,
            updated_at: original_updated_at,
            summary: Some("stale".to_string()),
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    let adapter = AntigravityRuntimeAdapter::with_layout(layout)
        .without_system_agy_probe()
        .with_store(store.clone());
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-ls-anchor".to_string(),
            ls_address: ls_addr.to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    let changed = adapter.reconcile_busy_sessions(&peer).await;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].session_id, "conv-orphan-busy");
    assert_eq!(changed[0].run_state, RunState::Idle);
    assert!(!changed[0].stalled);
    assert!(changed[0].busy_since.is_none());
    assert_eq!(changed[0].updated_at, original_updated_at);
    assert_eq!(changed[0].title.as_deref(), Some("Orphan Busy"));
    assert_eq!(changed[0].workspace_path.as_deref(), Some("/tmp/ws"));
    assert_eq!(changed[0].summary.as_deref(), Some("stale"));

    let persisted = store
        .get_session(&peer.id, "conv-orphan-busy")
        .unwrap()
        .expect("persisted session");
    assert_eq!(persisted.run_state, RunState::Idle);
    assert!(!persisted.stalled);
    assert!(persisted.busy_since.is_none());
}

#[tokio::test]
async fn sidecar_connected_wakes_idle_app_only_existing_session() {
    use rusqlite::Connection;

    let dir = tempfile::TempDir::new().unwrap();
    let gemini = dir.path().join(".gemini");
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: gemini.clone(),
    };
    let db_path = gemini.join("antigravity").join("conversation_summaries.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
        ["conv-sidecar-app-only"],
    )
    .unwrap();
    drop(conn);

    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout).without_system_agy_probe(),
    );
    let peer = make_peer(DispatchPreference::AppOnly);

    // 0. Before LS/sidecar/waiter is present, peer is offline.
    assert!(!adapter.is_online(&peer).await);

    // Simulate Antigravity Desktop running (live LS registered) while the target
    // conversation is idle without flock_wait_inbox or an active flock-wake sidecar.
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-sidecar-app-only".to_string(),
            ls_address: "127.0.0.1:1".to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    // 1. Online Desktop peer without sidecar or flock_wait_inbox: not idle, not resumable, wait reason is app_only_no_waiter.
    assert!(adapter.is_online(&peer).await);
    assert!(!adapter.is_session_idle(&peer, "conv-sidecar-app-only").await.unwrap());
    assert!(!adapter.can_resume_session(&peer, "conv-sidecar-app-only").await);
    let reason = adapter
        .session_wait_reason(&peer, "conv-sidecar-app-only")
        .await
        .expect("must explain app_only_no_waiter");
    assert!(reason.contains("app_only_no_waiter"), "got: {reason}");

    // 2. agentapi_available=false does not mark sidecar connected.
    let no_api = adapter.poll_sidecar_command(5, false).await;
    assert!(no_api.timed_out);
    assert!(!adapter.sidecar().is_connected());

    // 3. Connect sidecar poller in background.
    let adapter_poll = Arc::clone(&adapter);
    let poller = tokio::spawn(async move {
        let next = adapter_poll.poll_sidecar_command(5, true).await;
        assert!(!next.timed_out);
        let cmd = next.command.expect("must receive send_message command");
        assert_eq!(cmd.kind, "send_message");
        assert_eq!(cmd.conversation_id, "conv-sidecar-app-only");
        assert!(cmd.prompt.contains("Wake via sidecar!"));
        assert!(
            adapter_poll
                .report_sidecar_result(flock_adapter_antigravity::SidecarCommandResultRequest {
                    command_id: cmd.command_id.clone(),
                    ok: true,
                    outcome_uncertain: Some(false),
                    error: None,
                    stdout: Some("sent".to_string()),
                    stderr: None,
                })
                .await
        );
        cmd
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.sidecar().is_connected() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(adapter.is_online(&peer).await);
    assert!(adapter.is_session_idle(&peer, "conv-sidecar-app-only").await.unwrap());
    assert!(adapter.can_resume_session(&peer, "conv-sidecar-app-only").await);
    assert!(adapter.session_wait_reason(&peer, "conv-sidecar-app-only").await.is_none());

    // 4. Dispatch Existing { fallback_to_new: false } succeeds via app_sidecar and marks session Busy.
    let out = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-sidecar".to_string(),
            session_key: "conv-sidecar-app-only".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-sidecar-app-only".to_string(),
                fallback_to_new: false,
            },
            messages: vec![make_msg("m-sc-1", "room-sidecar", "dsh", "Wake via sidecar!")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    let _cmd = poller.await.unwrap();
    assert!(out.delivered);
    assert_eq!(out.channel, "app_sidecar");
    assert_eq!(out.actual_session_id, "conv-sidecar-app-only");
    assert!(adapter.registry().is_active_hook_turn("conv-sidecar-app-only").await);
}

#[tokio::test]
async fn sidecar_error_respects_fallback_to_new_flag() {
    use rusqlite::Connection;

    let dir = tempfile::TempDir::new().unwrap();
    let gemini = dir.path().join(".gemini");
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: gemini.clone(),
    };
    let db_path = gemini.join("antigravity").join("conversation_summaries.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (conversation_id TEXT PRIMARY KEY)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries (conversation_id) VALUES (?1)",
        ["conv-sc-err"],
    )
    .unwrap();
    drop(conn);

    let created_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cc = Arc::clone(&created_count);
    let ls_app = axum::Router::new().route(
        "/product.v1.ConversationService/CreateConversation",
        axum::routing::post(move || {
            let cc = Arc::clone(&cc);
            async move {
                cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::Json(serde_json::json!({
                    "conversation": { "id": "conv-sc-fallback" }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ls_app).await;
    });

    let (ui_tx, _ui_rx) = broadcast::channel(32);
    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout)
            .without_system_agy_probe()
            .with_ui_tx(ui_tx),
    );
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-sc-err".to_string(),
            ls_address: ls_addr.to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    // Poller fails both send_message attempts.
    let adapter_poll = Arc::clone(&adapter);
    let poller = tokio::spawn(async move {
        for _ in 0..2 {
            let next = adapter_poll.poll_sidecar_command(5, true).await;
            let cmd = next.command.expect("must receive command");
            adapter_poll
                .report_sidecar_result(flock_adapter_antigravity::SidecarCommandResultRequest {
                    command_id: cmd.command_id,
                    ok: false,
                    outcome_uncertain: Some(false),
                    error: Some("cross-project denied".to_string()),
                    stdout: None,
                    stderr: None,
                })
                .await;
        }
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.sidecar().is_connected() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let peer = make_peer(DispatchPreference::AppOnly);
    let strict_out = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "r-sc".to_string(),
            session_key: "conv-sc-err".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-sc-err".to_string(),
                fallback_to_new: false,
            },
            messages: vec![make_msg("m1", "r-sc", "dsh", "strict")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!strict_out.delivered);
    assert_eq!(strict_out.channel, "app_sidecar");
    assert!(
        strict_out
            .defer_reason
            .as_deref()
            .unwrap_or("")
            .contains("cross-project denied")
    );
    assert!(
        !adapter.tailer().is_tailing("conv-sc-err").await,
        "a definite sidecar failure before turn start must stop the transcript tailer"
    );
    assert_eq!(created_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    let fallback_out = adapter
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "r-sc".to_string(),
            session_key: "conv-sc-err".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-sc-err".to_string(),
                fallback_to_new: true,
            },
            messages: vec![make_msg("m2", "r-sc", "dsh", "fallback")],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    poller.await.unwrap();
    assert!(fallback_out.delivered);
    assert_eq!(fallback_out.actual_session_id, "conv-sc-fallback");
    assert_eq!(created_count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pre_invocation_zero_drains_staged_inbox_into_inject_steps() {
    let adapter = AntigravityRuntimeAdapter::new();
    adapter
        .inbox()
        .push_messages(
            "conv-pre-inv",
            vec![make_msg("m-pre-1", "room-pre", "dsh", "hello on turn start")],
        )
        .await;

    // invocationNum == 1 must NOT drain inbox.
    let mid_turn = adapter
        .handle_hook(
            "PreInvocation",
            &AntigravityHookPayload {
                conversation_id: Some("conv-pre-inv".to_string()),
                invocation_num: Some(1),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(mid_turn, AntigravityHookResponse::empty());
    assert_eq!(adapter.inbox().pending_count("conv-pre-inv").await, 1);

    // invocationNum == 0 MUST drain inbox into injectSteps[0].systemMessage.systemMessage.
    let first_call = adapter
        .handle_hook(
            "PreInvocation",
            &AntigravityHookPayload {
                conversation_id: Some("conv-pre-inv".to_string()),
                invocation_num: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(first_call.decision.is_none());
    assert!(first_call.reason.is_none());
    let steps = first_call.inject_steps.expect("must return injectSteps");
    assert_eq!(steps.len(), 1);
    let text = steps[0]
        .pointer("/systemMessage/systemMessage")
        .and_then(serde_json::Value::as_str)
        .expect("must contain nested systemMessage");
    assert!(text.contains("hello on turn start"));
    assert!(text.contains("room=room-pre"));
    assert_eq!(adapter.inbox().pending_count("conv-pre-inv").await, 0);
}

#[tokio::test]
async fn invalid_conversation_ids_are_rejected_by_runtime_and_http_routes() {
    let adapter = Arc::new(AntigravityRuntimeAdapter::new());
    let long_bad = "a".repeat(129);
    let bad_ids = [
        "abc&calc",
        "a\" & echo pwn",
        "abc def",
        "conv%PATH%",
        "a|whoami",
        "a/b",
        "a.b..c",
        long_bad.as_str(),
    ];

    for bad in bad_ids {
        let reg_err = adapter
            .register_env(RegisterAntigravityEnvRequest {
                conversation_id: bad.to_string(),
                ls_address: "127.0.0.1:1".to_string(),
                csrf_token: "tok".to_string(),
                project_id: None,
            })
            .await
            .expect_err("register_env must reject unsafe conversation_id");
        assert!(reg_err.to_string().contains("invalid conversation_id"));

        let wait_err = adapter
            .wait_inbox(bad, 1)
            .await
            .expect_err("wait_inbox must reject unsafe session_id");
        assert!(wait_err.to_string().contains("invalid session_id"));

        let hook_err = adapter
            .handle_hook(
                "SessionStart",
                &AntigravityHookPayload {
                    conversation_id: Some(bad.to_string()),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect_err("hook must reject unsafe conversation_id");
        assert!(hook_err.to_string().contains("invalid conversation_id"));

        let dispatch_err = adapter
            .dispatch(AdapterDispatchRequest {
                peer: make_peer(DispatchPreference::AppOnly),
                room_id: "room-bad-id".to_string(),
                session_key: bad.to_string(),
                strategy: SessionStrategy::Existing {
                    session_id: bad.to_string(),
                    fallback_to_new: false,
                },
                messages: vec![make_msg("m-bad", "room-bad-id", "dsh", "no shell")],
                caller_workspace: None,
                is_new_session: false,
                timeout_secs: None,
            })
            .await
            .expect_err("dispatch must reject unsafe session key");
        assert!(dispatch_err.to_string().contains("invalid"));
    }

    let app = router(Arc::clone(&adapter));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let reg_resp = client
        .post(format!("{base}/register-env"))
        .json(&json!({
            "conversation_id": "abc&calc",
            "ls_address": "127.0.0.1:1",
            "csrf_token": "tok"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let wait_resp = client
        .get(format!("{base}/wait-inbox?session=abc%26calc&timeout_secs=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(wait_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let hook_resp = client
        .post(format!("{base}/hook"))
        .json(&json!({
            "event": "SessionStart",
            "payload": { "hookEventName": "SessionStart", "conversationId": "a\" & echo pwn" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(hook_resp.status(), reqwest::StatusCode::BAD_REQUEST);
    server.abort();
}

#[tokio::test]
async fn sidecar_bridge_unclaimed_timeout_is_definite_and_removes_queued_command() {
    let bridge = AntigravitySidecarBridge::default();
    let err = bridge
        .send_message("conv-safe", "hello", Duration::from_millis(25))
        .await
        .expect_err("unclaimed command must time out");
    assert!(matches!(err, SidecarSendError::DefiniteNotStarted(_)), "{err:?}");
    assert!(err.to_string().contains("before any poller claimed"));

    let next = bridge.poll_next_command(1, || {}).await;
    assert!(next.timed_out);
    assert!(next.command.is_none(), "timed-out unclaimed command must be removed from the queue");
}

#[tokio::test]
async fn sidecar_bridge_claimed_timeout_is_uncertain_and_not_replayable() {
    let bridge = Arc::new(AntigravitySidecarBridge::default());
    let send_bridge = Arc::clone(&bridge);
    let poll_bridge = Arc::clone(&bridge);

    let sender = async move {
        send_bridge
            .send_message("conv-claimed", "hello", Duration::from_millis(80))
            .await
    };
    let poller = async move { poll_bridge.poll_next_command(5, || {}).await };
    let (send_res, poll_res) = tokio::join!(sender, poller);

    let cmd = poll_res.command.expect("sidecar must claim queued command");
    assert_eq!(cmd.conversation_id, "conv-claimed");
    let err = send_res.expect_err("claimed command without result must time out");
    assert!(
        matches!(err, SidecarSendError::OutcomeUncertain(_)),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("may have started"));

    let late = bridge
        .report_result(SidecarCommandResultRequest {
            command_id: cmd.command_id,
            ok: true,
            outcome_uncertain: Some(false),
            error: None,
            stdout: Some("late".to_string()),
            stderr: None,
        })
        .await;
    assert!(!late, "late result after uncertain timeout must not match a replayable command");
}

#[tokio::test]
async fn sidecar_bridge_explicit_timeout_kill_result_is_classified_uncertain() {
    let bridge = Arc::new(AntigravitySidecarBridge::default());
    let send_bridge = Arc::clone(&bridge);
    let poll_bridge = Arc::clone(&bridge);
    let report_bridge = Arc::clone(&bridge);

    let sender = async move {
        send_bridge
            .send_message("conv-agent-timeout", "hello", Duration::from_secs(2))
            .await
    };
    let poller = async move {
        let next = poll_bridge.poll_next_command(5, || {}).await;
        let cmd = next.command.expect("sidecar must claim queued command");
        let reported = report_bridge
            .report_result(SidecarCommandResultRequest {
                command_id: cmd.command_id.clone(),
                ok: false,
                outcome_uncertain: Some(true),
                error: Some("agentapi send-message killed after timeout".to_string()),
                stdout: None,
                stderr: None,
            })
            .await;
        (cmd, reported)
    };
    let (send_res, poll_res) = tokio::join!(sender, poller);
    let (_cmd, reported) = poll_res;
    assert!(reported);
    let err = send_res.expect_err("timed-out/killed agentapi must not be reported delivered");
    assert!(
        matches!(err, SidecarSendError::OutcomeUncertain(_)),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("killed after timeout"));
}

#[tokio::test]
async fn sidecar_uncertain_timeout_preserves_tail_and_does_not_fallback() {
    let dir = TempDir::new().unwrap();
    let gemini = dir.path().join(".gemini");
    let layout = AntigravityLayout {
        home_dir: dir.path().to_path_buf(),
        gemini_home: gemini,
    };
    let (ui_tx, _ui_rx) = broadcast::channel(32);
    let adapter = Arc::new(
        AntigravityRuntimeAdapter::with_layout(layout)
            .without_system_agy_probe()
            .with_ui_tx(ui_tx)
            .with_sidecar_dispatch_timeout(Duration::from_millis(80)),
    );
    adapter
        .register_env(RegisterAntigravityEnvRequest {
            conversation_id: "conv-sidecar-uncertain".to_string(),
            ls_address: "127.0.0.1:1".to_string(),
            csrf_token: "tok".to_string(),
            project_id: None,
        })
        .await
        .unwrap();

    let adapter_poll = Arc::clone(&adapter);
    let poller = tokio::spawn(async move {
        let next = adapter_poll.poll_sidecar_command(5, true).await;
        assert!(!next.timed_out);
        next.command.expect("must claim send_message command")
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while !adapter.sidecar().is_connected() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(adapter.sidecar().is_connected());

    let out = adapter
        .dispatch(AdapterDispatchRequest {
            peer: make_peer(DispatchPreference::AppOnly),
            room_id: "room-sidecar-uncertain".to_string(),
            session_key: "conv-sidecar-uncertain".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "conv-sidecar-uncertain".to_string(),
                fallback_to_new: true,
            },
            messages: vec![make_msg(
                "m-uncertain",
                "room-sidecar-uncertain",
                "dsh",
                "Do not execute twice",
            )],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    let _cmd = poller.await.unwrap();

    assert!(!out.delivered);
    assert_eq!(out.channel, "app_sidecar_uncertain");
    assert!(
        out.defer_reason
            .as_deref()
            .unwrap_or("")
            .contains("dispatch_outcome_uncertain")
    );
    assert!(
        adapter
            .tailer()
            .is_tailing("conv-sidecar-uncertain")
            .await,
        "uncertain sidecar outcome must retain transcript fallback"
    );
    assert!(
        adapter
            .registry()
            .is_active_hook_turn("conv-sidecar-uncertain")
            .await,
        "optimistic Busy state must not be rolled back when the turn may have started"
    );
}
