//! Unit + integration tests for the bidirectional `codex app-server` stdio JSON-RPC transport.

#[path = "support/fake_codex.rs"]
mod fake_codex;

use fake_codex::find_forbidden_key;
#[cfg(unix)]
use fake_codex::{FakeCodex, assert_zero_interference, pid_alive};
use flock_adapter_codex::{
    AppServerEventMapper, CodexCliMode, DefaultElicitationHandler, ElicitationHandler,
    ElicitationRequestContext, ElicitationResolution, build_app_server_args,
    build_initialize_params, build_thread_request, build_turn_start_params,
    elicitation_accept_session_result, elicitation_connector_id, elicitation_decline_result,
    is_computer_use_elicitation, resolve_server_request,
};
#[cfg(unix)]
use flock_adapter_codex::{
    CodexAppServerError, CodexAppServerRequest, CodexCliRunOutcome, run_codex_app_server,
};
use flock_core::{StreamDeltaKind, WsUiEvent};
use serde_json::{Value, json};
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::{Duration, Instant};
#[cfg(unix)]
use tempfile::TempDir;
#[cfg(unix)]
use tokio::sync::broadcast;

fn ctx() -> ElicitationRequestContext {
    ElicitationRequestContext::new(
        "chatgpt",
        "thr-1",
        Some("room-1".to_string()),
        Some("msg-1".to_string()),
    )
    .with_request_id("0")
}

fn cua_params() -> Value {
    json!({
        "threadId": "thr-1",
        "turnId": "turn-1",
        "serverName": "cua_repl",
        "environmentId": null,
        "mode": "form",
        "message": "Allow Computer Use to use \"Google Chrome\"?",
        "requestedSchema": { "type": "object", "properties": {} },
        "_meta": {
            "codex_approval_kind": "mcp_tool_call",
            "connector_id": "computer-use",
            "connector_name": "Computer Use",
            "persist": ["session", "always"],
            "tool_name": "get_app",
            "tool_params": { "app": "com.google.Chrome" }
        }
    })
}

#[cfg(unix)]
fn drain(rx: &mut broadcast::Receiver<WsUiEvent>) -> Vec<WsUiEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

#[cfg(unix)]
fn deltas_of(events: &[WsUiEvent], kind: StreamDeltaKind) -> Vec<flock_core::StreamDeltaPayload> {
    events
        .iter()
        .filter_map(|e| match e {
            WsUiEvent::StreamDelta(d) if d.kind == kind => Some(d.clone()),
            _ => None,
        })
        .collect()
}

// ============================================================================
// Pure unit tests
// ============================================================================

#[test]
fn request_builders_are_zero_interference() {
    assert_eq!(build_app_server_args(), vec!["app-server".to_string()]);

    let init = build_initialize_params();
    assert_eq!(init["clientInfo"]["name"], "flock");
    assert!(find_forbidden_key(&init).is_none());

    let (m, p) = build_thread_request(
        &CodexCliMode::New {
            cwd: Some("/work/repo".to_string()),
        },
        false,
    );
    assert_eq!(m, "thread/start");
    assert_eq!(p, json!({ "cwd": "/work/repo" }));

    let (m, p) = build_thread_request(&CodexCliMode::New { cwd: None }, false);
    assert_eq!(m, "thread/start");
    assert_eq!(p, json!({}));

    let (m, p) = build_thread_request(
        &CodexCliMode::Resume {
            session_id: " thr-9 ".to_string(),
            cwd: Some("/work/repo".to_string()),
        },
        false,
    );
    assert_eq!(m, "thread/resume");
    assert_eq!(
        p,
        json!({ "threadId": "thr-9", "cwd": "/work/repo", "excludeTurns": true })
    );
    assert!(find_forbidden_key(&p).is_none());

    let (m, p_skip) = build_thread_request(
        &CodexCliMode::New {
            cwd: Some("/work/repo".to_string()),
        },
        true,
    );
    assert_eq!(m, "thread/start");
    assert_eq!(
        p_skip,
        json!({
            "cwd": "/work/repo",
            "approvalPolicy": "never",
            "sandbox": "danger-full-access",
        })
    );

    let t = build_turn_start_params("thr-9", "-- hello\nworld");
    assert_eq!(
        t,
        json!({ "threadId": "thr-9", "input": [{ "type": "text", "text": "-- hello\nworld" }] })
    );
    assert!(find_forbidden_key(&t).is_none());
}

#[test]
fn computer_use_detection_covers_meta_connector_and_server_aliases() {
    assert!(is_computer_use_elicitation(&cua_params()));
    assert_eq!(
        elicitation_connector_id(&cua_params()).as_deref(),
        Some("computer-use")
    );
    assert!(is_computer_use_elicitation(
        &json!({ "serverName": "cua_repl", "message": "x" })
    ));
    assert!(is_computer_use_elicitation(
        &json!({ "serverName": "x", "_meta": { "connector_id": "Computer_Use" } })
    ));
    assert!(is_computer_use_elicitation(
        &json!({ "connectorId": "unified-computer-use" })
    ));
    assert!(!is_computer_use_elicitation(
        &json!({ "serverName": "github", "_meta": { "connector_id": "github" } })
    ));
    assert!(!is_computer_use_elicitation(&json!({})));
    assert!(!is_computer_use_elicitation(&json!("garbage")));
    assert_eq!(
        elicitation_connector_id(
            &json!({ "serverName": "srv", "_meta": { "connector_id": "conn" } })
        )
        .as_deref(),
        Some("conn")
    );
}

#[test]
fn default_elicitation_handler_accepts_cua_and_declines_others() {
    let accepted = DefaultElicitationHandler.resolve(&cua_params(), &ctx());
    assert_eq!(accepted.result, elicitation_accept_session_result());
    assert_eq!(
        accepted.result,
        json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
    );
    let audit = accepted.audit.expect("audit");
    assert_eq!(audit.kind, StreamDeltaKind::Status);
    assert!(audit.delta.contains("Auto-approved"));
    assert!(audit.delta.contains("Google Chrome"));
    assert_eq!(audit.room_id.as_deref(), Some("room-1"));
    assert!(accepted.blocked.is_none());

    let declined = DefaultElicitationHandler.resolve(
        &json!({ "serverName": "evil", "message": "secrets?", "_meta": { "connector_id": "evil-conn" } }),
        &ctx(),
    );
    assert_eq!(declined.result, elicitation_decline_result());
    assert_eq!(declined.result, json!({ "action": "decline" }));
    assert_eq!(declined.audit.as_ref().unwrap().is_error, Some(true));
    let blocked = declined.blocked.expect("blocked");
    assert!(blocked.reason.contains("evil-conn"));
    assert_eq!(blocked.request_id.as_deref(), Some("0"));
    assert_eq!(blocked.session_id, "thr-1");

    // Malformed payload never panics and is declined.
    let malformed = DefaultElicitationHandler.resolve(&Value::Null, &ctx());
    assert_eq!(malformed.result, elicitation_decline_result());
}

#[test]
fn server_requests_are_always_answered_with_echoed_ids() {
    // Elicitation routed through a custom handler (closure).
    let accept_all = |_: &Value, _: &ElicitationRequestContext| ElicitationResolution {
        result: elicitation_accept_session_result(),
        audit: None,
        blocked: None,
    };
    let reply = resolve_server_request(
        &json!(0),
        "mcpServer/elicitation/request",
        &json!({ "serverName": "github" }),
        &ctx(),
        Some(&accept_all),
        false,
    );
    assert_eq!(reply.response["id"], json!(0));
    assert_eq!(reply.response["result"]["action"], "accept");
    assert!(reply.events.is_empty());

    // Default handler when none supplied.
    let reply = resolve_server_request(
        &json!(5),
        "mcpServer/elicitation/request",
        &cua_params(),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"]["_meta"]["persist"], "session");
    assert!(matches!(reply.events[0], WsUiEvent::StreamDelta(_)));

    let reply = resolve_server_request(
        &json!("abc"),
        "item/commandExecution/requestApproval",
        &json!({ "command": "rm -rf /" }),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["id"], json!("abc"));
    assert_eq!(reply.response["result"], json!({ "decision": "decline" }));
    assert!(
        reply
            .events
            .iter()
            .any(|e| matches!(e, WsUiEvent::ApprovalBlocked(b) if b.reason.contains("rm -rf /")))
    );

    let reply = resolve_server_request(
        &json!(1),
        "item/fileChange/requestApproval",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"]["decision"], "decline");
    let reply = resolve_server_request(
        &json!(2),
        "execCommandApproval",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"]["decision"], "denied");
    let reply = resolve_server_request(
        &json!(3),
        "applyPatchApproval",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"]["decision"], "denied");
    let reply = resolve_server_request(
        &json!(4),
        "item/permissions/requestApproval",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"]["permissions"], json!({}));

    // When skip_permissions=true, approvals are auto-accepted without emitting ApprovalBlocked.
    let reply = resolve_server_request(
        &json!("auto-1"),
        "item/commandExecution/requestApproval",
        &json!({ "command": "cargo test" }),
        &ctx(),
        None,
        true,
    );
    assert_eq!(reply.response["result"], json!({ "decision": "accept" }));
    assert!(
        !reply
            .events
            .iter()
            .any(|e| matches!(e, WsUiEvent::ApprovalBlocked(_)))
    );
    let reply = resolve_server_request(
        &json!("auto-2"),
        "item/fileChange/requestApproval",
        &json!({}),
        &ctx(),
        None,
        true,
    );
    assert_eq!(reply.response["result"], json!({ "decision": "accept" }));
    let reply = resolve_server_request(
        &json!("auto-3"),
        "execCommandApproval",
        &json!({}),
        &ctx(),
        None,
        true,
    );
    assert_eq!(reply.response["result"], json!({ "decision": "approved" }));
    let reply = resolve_server_request(
        &json!("auto-4"),
        "applyPatchApproval",
        &json!({}),
        &ctx(),
        None,
        true,
    );
    assert_eq!(reply.response["result"], json!({ "decision": "approved" }));
    let reply = resolve_server_request(
        &json!("auto-5"),
        "item/permissions/requestApproval",
        &json!({ "permissions": { "network": true } }),
        &ctx(),
        None,
        true,
    );
    assert_eq!(
        reply.response["result"],
        json!({ "permissions": { "network": true }, "scope": "session" })
    );

    let reply = resolve_server_request(
        &json!(5),
        "item/tool/requestUserInput",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["result"], json!({ "answers": {} }));
    let reply =
        resolve_server_request(&json!(6), "item/tool/call", &json!({}), &ctx(), None, false);
    assert_eq!(reply.response["result"]["success"], false);

    let reply = resolve_server_request(
        &json!("srv-x"),
        "account/chatgptAuthTokens/refresh",
        &json!({}),
        &ctx(),
        None,
        false,
    );
    assert_eq!(reply.response["id"], json!("srv-x"));
    assert_eq!(reply.response["error"]["code"], -32601);
    assert!(reply.response.get("result").is_none());
}

#[test]
fn event_mapper_streams_deduplicated_text_thinking_and_tools() {
    let mut m = AppServerEventMapper::new("chatgpt", "thr-1", Some("room".into()), None);

    let d = m.handle_notification(
        "item/agentMessage/delta",
        &json!({ "threadId": "thr-1", "itemId": "m1", "delta": "Hello " }),
    );
    assert_eq!(d[0].kind, StreamDeltaKind::Text);
    assert_eq!(d[0].delta, "Hello ");
    let d = m.handle_notification(
        "item/agentMessage/delta",
        &json!({ "itemId": "m1", "delta": "world" }),
    );
    assert_eq!(d[0].delta, "world");
    // Completed item only emits the unseen suffix (none here).
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "m1", "type": "agentMessage", "text": "Hello world" } }),
    );
    assert!(d.is_empty());
    // Completed item longer than streamed text emits only the suffix.
    m.handle_notification(
        "item/agentMessage/delta",
        &json!({ "itemId": "m2", "delta": "Par" }),
    );
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "m2", "type": "agentMessage", "text": "Partial" } }),
    );
    assert_eq!(d[0].delta, "tial");
    // Completed item without any deltas emits full text.
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "m3", "type": "agentMessage", "text": "Fresh" } }),
    );
    assert_eq!(d[0].delta, "Fresh");
    assert_eq!(
        m.final_reply().as_deref(),
        Some("Hello world\nPartial\nFresh")
    );

    // Reasoning: streamed deltas, then completed item does not duplicate.
    let d = m.handle_notification(
        "item/reasoning/summaryTextDelta",
        &json!({ "itemId": "r1", "delta": "Think" }),
    );
    assert_eq!(d[0].kind, StreamDeltaKind::Thinking);
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "r1", "type": "reasoning", "summary": ["Think"], "content": [] } }),
    );
    assert!(d.is_empty());
    // Reasoning backfilled when nothing streamed.
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "r2", "type": "reasoning", "summary": [], "content": ["raw thought"] } }),
    );
    assert_eq!(d[0].delta, "raw thought");

    // Tools.
    let d = m.handle_notification(
        "item/started",
        &json!({ "item": { "id": "c1", "type": "commandExecution", "command": "ls", "status": "inProgress" } }),
    );
    assert_eq!(d[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d[0].tool_name.as_deref(), Some("shell"));
    assert_eq!(d[0].tool_input.as_deref(), Some("ls"));
    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "c1", "type": "commandExecution", "command": "ls", "status": "failed", "aggregatedOutput": "boom", "exitCode": 2 } }),
    );
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d[0].tool_output.as_deref(), Some("boom"));
    assert_eq!(d[0].is_error, Some(true));
    // Duplicate completion is ignored.
    assert!(
        m.handle_notification(
            "item/completed",
            &json!({ "item": { "id": "c1", "type": "commandExecution", "exitCode": 2 } }),
        )
        .is_empty()
    );

    let d = m.handle_notification(
        "item/completed",
        &json!({ "item": { "id": "mcp1", "type": "mcpToolCall", "server": "cua_repl", "tool": "get_app", "status": "completed",
                           "arguments": { "app": "Chrome" }, "result": { "content": [{ "type": "text", "text": "ok" }] }, "error": null } }),
    );
    assert_eq!(d.len(), 2, "ToolCall backfilled + ToolResult");
    assert_eq!(d[0].tool_name.as_deref(), Some("cua_repl.get_app"));
    assert_eq!(d[1].tool_output.as_deref(), Some("ok"));
    assert_eq!(d[1].is_error, Some(false));

    // Warnings / errors.
    assert!(
        m.handle_notification(
            "configWarning",
            &json!({ "summary": "Codex is ignoring 1 unrecognized configuration setting." }),
        )
        .is_empty()
    );
    assert!(
        m.handle_notification(
            "error",
            &json!({ "error": { "message": "Codex is ignoring foo" }, "willRetry": false })
        )
        .is_empty()
    );
    let d = m.handle_notification(
        "error",
        &json!({ "error": { "message": "transient" }, "willRetry": true }),
    );
    assert_eq!(d[0].is_error, Some(false));
    assert!(m.error_message().is_none());
    let d = m.handle_notification(
        "error",
        &json!({ "error": { "message": "fatal" }, "willRetry": false }),
    );
    assert_eq!(d[0].kind, StreamDeltaKind::Status);
    assert_eq!(d[0].is_error, Some(true));
    assert_eq!(m.error_message(), Some("fatal"));

    assert!(
        m.handle_notification("thread/tokenUsage/updated", &json!({}))
            .is_empty()
    );
}

// ============================================================================
// Integration tests against a fake `codex app-server` (Python 3)
// ============================================================================

#[cfg(unix)]
struct RunResult {
    result: Result<CodexCliRunOutcome, CodexAppServerError>,
    events: Vec<WsUiEvent>,
    discovered: Vec<String>,
    elapsed: Duration,
}

#[cfg(unix)]
async fn run_fake(
    fake: &FakeCodex,
    mode: CodexCliMode,
    handler: Option<Arc<dyn ElicitationHandler>>,
    timeout: Duration,
    handshake_timeout: Duration,
) -> RunResult {
    let (tx, mut rx) = broadcast::channel::<WsUiEvent>(256);
    let discovered = Arc::new(Mutex::new(Vec::<String>::new()));
    let disc = Arc::clone(&discovered);
    let on_disc = move |sid: &str| disc.lock().unwrap().push(sid.to_string());
    let started = Instant::now();
    let result = run_codex_app_server(CodexAppServerRequest {
        codex_bin: &fake.bin,
        search_dirs: &[],
        mode: &mode,
        prompt: "[Flock room=room-1]\n\nFrom human (msg_id=m-1):\nopen chrome",
        peer_id: "chatgpt",
        initial_session_id: "__new__:room-1",
        room_id: Some("room-1".to_string()),
        message_id: Some("m-1".to_string()),
        ui_tx: Some(&tx),
        on_handshake_complete: None,
        on_session_discovered: Some(&on_disc),
        elicitation_handler: handler.as_deref(),
        interactive_approval: None,
        timeout,
        handshake_timeout,
        skip_permissions: false,
        model: None,
    })
    .await;
    let elapsed = started.elapsed();
    let discovered = discovered.lock().unwrap().clone();
    RunResult {
        result,
        events: drain(&mut rx),
        discovered,
        elapsed,
    }
}

#[cfg(unix)]
fn assert_all_dead(fake: &FakeCodex) {
    let pids = fake.pids();
    assert!(!pids.is_empty(), "fake codex never started");
    for pid in pids {
        assert!(
            !pid_alive(pid),
            "codex app-server pid {pid} is still running (orphan)"
        );
    }
}

#[cfg(unix)]
fn new_mode(dir: &Path) -> CodexCliMode {
    CodexCliMode::New {
        cwd: Some(dir.display().to_string()),
    }
}

#[cfg(unix)]
const T: Duration = Duration::from_secs(30);
#[cfg(unix)]
const HS: Duration = Duration::from_secs(10);

#[cfg(unix)]
#[tokio::test]
async fn app_server_handshake_streams_and_completes_turn() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "basic");
    let r = run_fake(&fake, new_mode(tmp.path()), None, T, HS).await;

    let outcome = r.result.expect("turn should succeed");
    assert_eq!(outcome.session_id.as_deref(), Some("thr-app-1"));
    assert_eq!(outcome.reply_text.as_deref(), Some("Hello from app-server"));
    assert!(!outcome.used_queue_fallback);
    assert_eq!(r.discovered, vec!["thr-app-1".to_string()]);

    // Text deltas stream incrementally, are not duplicated by item/completed, and foreign
    // sub-agent thread noise is filtered out.
    let text: String = deltas_of(&r.events, StreamDeltaKind::Text)
        .iter()
        .map(|d| d.delta.clone())
        .collect();
    assert_eq!(text, "Hello from app-server");
    assert!(
        deltas_of(&r.events, StreamDeltaKind::Text)
            .iter()
            .all(|d| d.session_id == "thr-app-1" && d.room_id.as_deref() == Some("room-1"))
    );
    let thinking: String = deltas_of(&r.events, StreamDeltaKind::Thinking)
        .iter()
        .map(|d| d.delta.clone())
        .collect();
    assert_eq!(thinking, "Planning the work");
    let calls = deltas_of(&r.events, StreamDeltaKind::ToolCall);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool_input.as_deref(), Some("ls -la"));
    let results = deltas_of(&r.events, StreamDeltaKind::ToolResult);
    assert_eq!(results[0].tool_output.as_deref(), Some("total 0"));
    assert_eq!(results[0].is_error, Some(false));
    // Nonfatal "Codex is ignoring" config warning is suppressed.
    assert!(deltas_of(&r.events, StreamDeltaKind::Status).is_empty());

    // Exact lifecycle on the wire.
    let recv = fake.received();
    let methods: Vec<&str> = recv.iter().filter_map(|m| m["method"].as_str()).collect();
    assert_eq!(
        methods,
        vec!["initialize", "initialized", "thread/start", "turn/start"]
    );
    assert_eq!(recv[0]["id"], json!(1));
    assert!(
        recv[1].get("id").is_none(),
        "initialized must be a notification"
    );
    assert_eq!(
        recv[2]["params"],
        json!({ "cwd": tmp.path().display().to_string() })
    );
    assert_eq!(recv[3]["params"]["threadId"], "thr-app-1");
    assert_eq!(
        recv[3]["params"]["input"][0]["text"],
        "[Flock room=room-1]\n\nFrom human (msg_id=m-1):\nopen chrome"
    );

    assert_eq!(fake.argvs(), vec![vec!["app-server".to_string()]]);
    assert_zero_interference(&fake);
    // stdin was closed (fake observed EOF) and the child was reaped.
    assert!(fake.entry("eof").is_some());
    assert_all_dead(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_auto_accepts_computer_use_and_answers_other_requests() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "elicit-cua");
    let r = run_fake(&fake, new_mode(tmp.path()), None, T, HS).await;
    let outcome = r.result.expect("turn should succeed");
    assert_eq!(outcome.reply_text.as_deref(), Some("Hello from app-server"));

    let resp = fake
        .entry("elicitation-response")
        .expect("elicitation answered");
    assert_eq!(resp["id"], json!(0));
    assert_eq!(
        resp["result"],
        json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
    );
    let unknown = fake.entry("unknown-response").expect("unknown answered");
    assert_eq!(unknown["id"], json!("srv-auth"));
    assert_eq!(unknown["error"]["code"], -32601);
    let approval = fake.entry("approval-response").expect("approval answered");
    assert_eq!(approval["id"], json!(7));
    assert_eq!(approval["result"]["decision"], "decline");

    let statuses = deltas_of(&r.events, StreamDeltaKind::Status);
    assert!(
        statuses
            .iter()
            .any(|s| s.delta.contains("Auto-approved") && s.delta.contains("computer-use"))
    );
    let blocked: Vec<_> = r
        .events
        .iter()
        .filter_map(|e| match e {
            WsUiEvent::ApprovalBlocked(b) => Some(b.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(blocked.len(), 1, "only the shell approval is blocked");
    assert!(blocked[0].reason.contains("rm -rf /tmp/x"));
    assert_eq!(blocked[0].session_id, "thr-app-1");

    let mcp = deltas_of(&r.events, StreamDeltaKind::ToolResult)
        .into_iter()
        .find(|d| d.call_id.as_deref() == Some("mcp1"))
        .expect("mcp tool result");
    assert_eq!(mcp.tool_output.as_deref(), Some("Chrome window ready"));
    assert_eq!(mcp.is_error, Some(false));
    assert_zero_interference(&fake);
    assert_all_dead(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_declines_unknown_elicitation_and_honors_custom_policy() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "elicit-other");
    let r = run_fake(&fake, new_mode(tmp.path()), None, T, HS).await;
    assert!(r.result.is_ok());
    let resp = fake.entry("elicitation-response").unwrap();
    assert_eq!(resp["result"], json!({ "action": "decline" }));
    assert!(r.events.iter().any(
        |e| matches!(e, WsUiEvent::ApprovalBlocked(b) if b.reason.contains("evil-connector") && b.request_id.as_deref() == Some("0"))
    ));
    let mcp = deltas_of(&r.events, StreamDeltaKind::ToolResult)
        .into_iter()
        .find(|d| d.call_id.as_deref() == Some("mcp1"))
        .unwrap();
    assert_eq!(mcp.is_error, Some(true));

    // A pluggable policy (e.g. `ApproveAll`) overrides the default.
    let tmp2 = TempDir::new().unwrap();
    let fake2 = FakeCodex::new(tmp2.path(), "elicit-other");
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_cb = Arc::clone(&seen);
    let approve_all: Arc<dyn ElicitationHandler> =
        Arc::new(move |p: &Value, c: &ElicitationRequestContext| {
            seen_cb.lock().unwrap().push(format!(
                "{}:{}",
                c.session_id,
                p["serverName"].as_str().unwrap_or("")
            ));
            ElicitationResolution {
                result: elicitation_accept_session_result(),
                audit: None,
                blocked: None,
            }
        });
    let r2 = run_fake(&fake2, new_mode(tmp2.path()), Some(approve_all), T, HS).await;
    assert!(r2.result.is_ok());
    assert_eq!(
        fake2.entry("elicitation-response").unwrap()["result"]["action"],
        "accept"
    );
    assert_eq!(seen.lock().unwrap().as_slice(), ["thr-app-1:evil_server"]);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_reports_handshake_then_session_once_before_turn_starts() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "gate");
    let bin = fake.bin.clone();
    let cwd = tmp.path().display().to_string();
    let callbacks = Arc::new(Mutex::new(Vec::<String>::new()));
    let calls = Arc::clone(&callbacks);
    let handle = tokio::spawn(async move {
        let mode = CodexCliMode::New { cwd: Some(cwd) };
        let on_handshake = || calls.lock().unwrap().push("initialized".into());
        let on_disc = |sid: &str| calls.lock().unwrap().push(sid.to_string());
        run_codex_app_server(CodexAppServerRequest {
            codex_bin: &bin,
            search_dirs: &[],
            mode: &mode,
            prompt: "hi",
            peer_id: "chatgpt",
            initial_session_id: "__new__:r",
            room_id: None,
            message_id: None,
            ui_tx: None,
            on_handshake_complete: Some(&on_handshake),
            on_session_discovered: Some(&on_disc),
            elicitation_handler: None,
            interactive_approval: None,
            timeout: T,
            handshake_timeout: HS,
            skip_permissions: false,
            model: None,
        })
        .await
    });

    tokio::time::timeout(Duration::from_secs(10), async {
        while callbacks.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("on_session_discovered must fire before turn/start resolves");
    assert_eq!(
        callbacks.lock().unwrap().as_slice(),
        ["initialized", "thr-app-1"]
    );
    assert!(
        !handle.is_finished(),
        "turn must still be blocked on the gate"
    );

    std::fs::write(&fake.gate, "go").unwrap();
    let out = handle.await.unwrap().expect("turn completes after gate");
    assert_eq!(out.session_id.as_deref(), Some("thr-app-1"));
    assert_eq!(
        callbacks.lock().unwrap().len(),
        2,
        "each callback fires once"
    );
    assert_all_dead(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_resumes_existing_thread_with_thread_id_and_cwd() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "basic");
    let mode = CodexCliMode::Resume {
        session_id: "thr-existing".to_string(),
        cwd: Some(tmp.path().display().to_string()),
    };
    let r = run_fake(&fake, mode, None, T, HS).await;
    let out = r.result.unwrap();
    assert_eq!(out.session_id.as_deref(), Some("thr-existing"));
    assert_eq!(r.discovered, vec!["thr-existing".to_string()]);
    let recv = fake.received();
    assert_eq!(recv[2]["method"], "thread/resume");
    assert_eq!(
        recv[2]["params"],
        json!({ "threadId": "thr-existing", "cwd": tmp.path().display().to_string(), "excludeTurns": true })
    );
    assert_zero_interference(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_reports_active_writer_conflict_on_resume() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "locked");
    let mode = CodexCliMode::Resume {
        session_id: "sess-locked".to_string(),
        cwd: None,
    };
    let r = run_fake(&fake, mode, None, T, HS).await;
    match r.result {
        Err(CodexAppServerError::ActiveWriterConflict(msg)) => {
            assert!(msg.contains("active writer"))
        }
        other => panic!("expected ActiveWriterConflict, got {other:?}"),
    }
    assert_all_dead(&fake);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_detects_legacy_and_mock_binaries_quickly() {
    // Legacy CLI rejecting the subcommand.
    let tmp = TempDir::new().unwrap();
    let legacy = FakeCodex::new(tmp.path(), "legacy");
    let r = run_fake(&legacy, new_mode(tmp.path()), None, T, HS).await;
    match &r.result {
        Err(CodexAppServerError::Unsupported(msg)) => {
            assert!(msg.contains("unrecognized subcommand"), "{msg}")
        }
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert!(r.discovered.is_empty());
    assert!(r.events.is_empty(), "no deltas leak from failed handshake");

    // Mock script that ignores argv and prints `codex exec --json` NDJSON, then hangs.
    let mock = FakeCodex::new(tmp.path(), "exec-json-only");
    let r = run_fake(&mock, new_mode(tmp.path()), None, T, HS).await;
    assert!(matches!(r.result, Err(CodexAppServerError::Unsupported(_))));
    assert!(
        r.discovered.is_empty(),
        "exec-style thread ids are not trusted"
    );
    assert!(
        r.elapsed < Duration::from_secs(8),
        "fail fast, took {:?}",
        r.elapsed
    );
    assert_all_dead(&mock);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_silent_initialize_is_a_retryable_handshake_timeout() {
    let tmp = TempDir::new().unwrap();
    let silent = FakeCodex::new(tmp.path(), "silent");
    let r = run_fake(
        &silent,
        new_mode(tmp.path()),
        None,
        T,
        Duration::from_secs(4),
    )
    .await;
    match &r.result {
        Err(err @ CodexAppServerError::HandshakeTimeout(_)) => {
            assert!(err.message().contains("initialize"), "{err}");
            assert!(err.to_string().contains("retry"), "{err}");
        }
        other => panic!("expected HandshakeTimeout, got {other:?}"),
    }
    assert!(r.discovered.is_empty());
    assert!(r.events.is_empty());
    assert!(r.elapsed < Duration::from_secs(12), "took {:?}", r.elapsed);
    assert_all_dead(&silent);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_surfaces_turn_failures_without_fallback() {
    let tmp = TempDir::new().unwrap();
    let failed = FakeCodex::new(tmp.path(), "turn-failed");
    let r = run_fake(&failed, new_mode(tmp.path()), None, T, HS).await;
    match &r.result {
        Err(CodexAppServerError::Failed(msg)) => assert!(msg.contains("model exploded")),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(
        deltas_of(&r.events, StreamDeltaKind::Status)
            .iter()
            .any(|d| d.is_error == Some(true) && d.delta == "model exploded")
    );
    assert_all_dead(&failed);

    let rejected = FakeCodex::new(tmp.path(), "turn-rejected");
    let r = run_fake(&rejected, new_mode(tmp.path()), None, T, HS).await;
    match &r.result {
        Err(CodexAppServerError::Failed(msg)) => assert!(msg.contains("turn rejected")),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_all_dead(&rejected);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_never_leaves_orphans_on_timeout_or_lingering_child() {
    let tmp = TempDir::new().unwrap();
    let hang = FakeCodex::new(tmp.path(), "hang");
    let r = run_fake(
        &hang,
        new_mode(tmp.path()),
        None,
        Duration::from_secs(6),
        HS,
    )
    .await;
    match &r.result {
        Err(CodexAppServerError::Failed(msg)) => assert!(msg.contains("timed out"), "{msg}"),
        other => panic!("expected timeout, got {other:?}"),
    }
    assert!(r.elapsed < Duration::from_secs(15));
    assert_all_dead(&hang);

    // Child that ignores stdin EOF after turn/completed is force-killed after the grace period.
    let linger = FakeCodex::new(tmp.path(), "linger");
    let r = run_fake(&linger, new_mode(tmp.path()), None, T, HS).await;
    assert_eq!(
        r.result.unwrap().reply_text.as_deref(),
        Some("Hello from app-server")
    );
    assert_all_dead(&linger);
}

#[cfg(unix)]
#[tokio::test]
async fn app_server_cancellation_kills_child() {
    let tmp = TempDir::new().unwrap();
    let fake = FakeCodex::new(tmp.path(), "hang");
    let bin = fake.bin.clone();
    let handle = tokio::spawn(async move {
        let mode = CodexCliMode::New { cwd: None };
        run_codex_app_server(CodexAppServerRequest {
            codex_bin: &bin,
            search_dirs: &[],
            mode: &mode,
            prompt: "hi",
            peer_id: "chatgpt",
            initial_session_id: "__new__:r",
            room_id: None,
            message_id: None,
            ui_tx: None,
            on_handshake_complete: None,
            on_session_discovered: None,
            elicitation_handler: None,
            interactive_approval: None,
            timeout: T,
            handshake_timeout: HS,
            skip_permissions: false,
            model: None,
        })
        .await
    });
    // Wait until the turn is running (command item emitted -> turn/start sent).
    tokio::time::timeout(Duration::from_secs(10), async {
        while !fake.received().iter().any(|m| m["method"] == "turn/start") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    handle.abort();
    let _ = handle.await;
    // kill_on_drop: give the runtime a moment to deliver SIGKILL and reap.
    let pids = fake.pids();
    tokio::time::timeout(Duration::from_secs(5), async {
        while pids.iter().any(|p| pid_alive(*p)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancelled dispatch must not leave codex app-server running");
}
