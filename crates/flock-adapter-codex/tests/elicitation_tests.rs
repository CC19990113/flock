#[path = "../src/elicitation.rs"]
mod elicitation;

use elicitation::{
    COMPUTER_USE_CONNECTOR_ID, ElicitationAction, ElicitationRequestContext,
    MCP_ELICITATION_REQUEST_METHOD, evaluate_elicitation, evaluate_parsed_elicitation,
    is_computer_use_connector, is_computer_use_server_name, parse_elicitation_request,
};
use flock_core::{ElicitationPolicy, StreamDeltaKind, WsUiEvent};
use serde_json::json;

fn sample_ctx() -> ElicitationRequestContext {
    ElicitationRequestContext::new(
        "chatgpt",
        "01a26418-1111-7222-8333-444455556666",
        Some("room-cua-1".to_string()),
        Some("msg-42".to_string()),
    )
    .with_request_id("0")
}

#[test]
fn parses_real_codex_app_server_cua_chrome_elicitation_envelope_and_params() {
    assert_eq!(
        MCP_ELICITATION_REQUEST_METHOD,
        "mcpServer/elicitation/request"
    );
    assert_eq!(COMPUTER_USE_CONNECTOR_ID, "computer-use");
    assert!(is_computer_use_connector("computer-use"));
    assert!(is_computer_use_connector("Computer_Use"));
    assert!(is_computer_use_connector("unified-computer-use"));
    assert!(!is_computer_use_connector("github"));
    assert!(is_computer_use_server_name("cua_repl"));
    assert!(is_computer_use_server_name("computer-use"));
    assert!(!is_computer_use_server_name("linear"));

    // Exact wire payload captured from codex app-server during `cua.getApp("Google Chrome")`
    let wire_envelope = json!({
        "id": 0,
        "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "01a26418-aaaa-7bbb-8ccc-ddddeeeeffff",
            "turnId": "01a26419-0000-7111-8222-333344445555",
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
                "riskLevel": "medium",
                "tool_name": "get_app",
                "tool_params": { "app": "com.google.Chrome" },
                "tool_params_display": [
                    { "name": "app", "display_name": "App", "value": "Google Chrome" }
                ]
            }
        }
    });

    let parsed = parse_elicitation_request(&wire_envelope);
    assert!(!parsed.is_malformed);
    assert!(parsed.is_computer_use());
    assert_eq!(parsed.rpc_id.as_deref(), Some("0"));
    assert_eq!(
        parsed.thread_id.as_deref(),
        Some("01a26418-aaaa-7bbb-8ccc-ddddeeeeffff")
    );
    assert_eq!(
        parsed.turn_id.as_deref(),
        Some("01a26419-0000-7111-8222-333344445555")
    );
    assert_eq!(parsed.server_name.as_deref(), Some("cua_repl"));
    assert_eq!(parsed.connector_id.as_deref(), Some("computer-use"));
    assert_eq!(parsed.connector_name.as_deref(), Some("Computer Use"));
    assert_eq!(parsed.tool_name.as_deref(), Some("get_app"));
    assert_eq!(parsed.target_app.as_deref(), Some("Google Chrome"));
    assert_eq!(parsed.mode.as_deref(), Some("form"));
    assert_eq!(
        parsed.message.as_deref(),
        Some("Allow Computer Use to use \"Google Chrome\"?")
    );
    assert_eq!(parsed.source_label(), "computer-use (cua_repl)");

    // Passing `params` directly produces identical parsed metadata (without envelope `rpc_id`)
    let parsed_params = parse_elicitation_request(&wire_envelope["params"]);
    assert!(!parsed_params.is_malformed);
    assert!(parsed_params.is_computer_use());
    assert_eq!(parsed_params.rpc_id, None);
    assert_eq!(parsed_params.connector_id, parsed.connector_id);
    assert_eq!(parsed_params.server_name, parsed.server_name);
    assert_eq!(parsed_params.target_app, parsed.target_app);
}

#[test]
fn tolerates_snake_case_camel_case_and_all_elicitation_modes() {
    // 1. Snake_case top-level fixture (`connector_id` + `server_name` + `_meta.tool_params.app` fallback)
    let snake_cua = json!({
        "thread_id": "thr-snake",
        "turn_id": "turn-snake",
        "server_name": "cua_repl",
        "connector_id": "computer_use",
        "_meta": {
            "toolName": "click_element",
            "toolParams": { "app": "com.google.Chrome" }
        }
    });
    let parsed_snake = parse_elicitation_request(&snake_cua);
    assert!(!parsed_snake.is_malformed);
    assert!(parsed_snake.is_computer_use());
    assert_eq!(parsed_snake.thread_id.as_deref(), Some("thr-snake"));
    assert_eq!(parsed_snake.turn_id.as_deref(), Some("turn-snake"));
    assert_eq!(parsed_snake.tool_name.as_deref(), Some("click_element"));
    assert_eq!(parsed_snake.target_app.as_deref(), Some("com.google.Chrome"));

    // 2. CamelCase `appConnectorId` in `_meta` + `mode: "url"`
    let url_mode = json!({
        "serverName": "github_oauth",
        "mode": "url",
        "url": "https://github.com/login/oauth/authorize",
        "elicitationId": "elic-99",
        "_meta": {
            "appConnectorId": "github-connector"
        }
    });
    let parsed_url = parse_elicitation_request(&url_mode);
    assert!(!parsed_url.is_malformed);
    assert!(!parsed_url.is_computer_use());
    assert_eq!(parsed_url.connector_id.as_deref(), Some("github-connector"));
    assert_eq!(parsed_url.elicitation_id.as_deref(), Some("elic-99"));
    assert_eq!(
        parsed_url.message.as_deref(),
        Some("https://github.com/login/oauth/authorize")
    );

    // 3. `mode: "openai/userVerification"` with `title` + `description`
    let verification_mode = json!({
        "serverName": "payments_mcp",
        "mode": "openai/userVerification",
        "title": "Confirm transfer",
        "description": "Verify identity before executing action",
        "challenge": "chal-123"
    });
    let parsed_ver = parse_elicitation_request(&verification_mode);
    assert!(!parsed_ver.is_malformed);
    assert!(!parsed_ver.is_computer_use());
    assert_eq!(
        parsed_ver.message.as_deref(),
        Some("Confirm transfer: Verify identity before executing action")
    );
}

#[test]
fn approve_computer_use_default_policy_accepts_cua_and_declines_non_cua() {
    let ctx = sample_ctx();

    // 1. CUA request -> auto-accepted with `persist: "session"`, audit status delta, NO ApprovalBlocked
    let cua_params = json!({
        "threadId": "01a26418-1111-7222-8333-444455556666",
        "serverName": "cua_repl",
        "mode": "form",
        "message": "Allow Computer Use to use \"Google Chrome\"?",
        "_meta": {
            "connector_id": "computer-use",
            "tool_name": "get_app",
            "tool_params_display": [{ "name": "app", "value": "Google Chrome" }]
        }
    });

    let accept_decision =
        evaluate_elicitation(ElicitationPolicy::ApproveComputerUse, &cua_params, &ctx);
    assert!(accept_decision.is_accepted());
    assert_eq!(accept_decision.action, ElicitationAction::Accept);
    assert_eq!(
        accept_decision.rpc_result,
        json!({
            "action": "accept",
            "content": {},
            "_meta": { "persist": "session" }
        })
    );
    assert_eq!(
        accept_decision.build_jsonrpc_response(json!(0)),
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "result": {
                "action": "accept",
                "content": {},
                "_meta": { "persist": "session" }
            }
        })
    );
    assert!(accept_decision.approval_blocked.is_none());
    assert_eq!(accept_decision.status_delta.kind, StreamDeltaKind::Status);
    assert_eq!(accept_decision.status_delta.peer_id, "chatgpt");
    assert_eq!(
        accept_decision.status_delta.room_id.as_deref(),
        Some("room-cua-1")
    );
    assert_eq!(
        accept_decision.status_delta.message_id.as_deref(),
        Some("msg-42")
    );
    assert_eq!(accept_decision.status_delta.is_error, Some(false));
    assert!(accept_decision.status_delta.delta.contains("Auto-approved"));
    assert!(accept_decision.status_delta.delta.contains("Google Chrome"));
    let accept_events = accept_decision.ui_events();
    assert_eq!(accept_events.len(), 1);
    assert!(matches!(accept_events[0], WsUiEvent::StreamDelta(_)));

    // 2. Non-CUA MCP server under ApproveComputerUse -> declined + status delta + ApprovalBlocked
    let non_cua_params = json!({
        "serverName": "slack_mcp",
        "mode": "form",
        "message": "Allow Slack MCP to post in #general?",
        "_meta": {
            "connector_id": "slack"
        }
    });
    let decline_decision =
        evaluate_elicitation(ElicitationPolicy::ApproveComputerUse, &non_cua_params, &ctx);
    assert!(!decline_decision.is_accepted());
    assert_eq!(decline_decision.action, ElicitationAction::Decline);
    assert_eq!(decline_decision.rpc_result, json!({ "action": "decline" }));
    assert_eq!(decline_decision.status_delta.kind, StreamDeltaKind::Status);
    assert_eq!(decline_decision.status_delta.is_error, Some(true));
    assert!(decline_decision.status_delta.delta.contains("Declined"));
    assert!(decline_decision.status_delta.delta.contains("slack"));

    let blocked = decline_decision
        .approval_blocked
        .as_ref()
        .expect("non-CUA decline must emit ApprovalBlockedPayload");
    assert_eq!(blocked.peer_id, "chatgpt");
    assert_eq!(blocked.session_id, "01a26418-1111-7222-8333-444455556666");
    assert_eq!(blocked.room_id.as_deref(), Some("room-cua-1"));
    assert_eq!(blocked.request_id.as_deref(), Some("0"));
    assert!(blocked.reason.contains("slack"));

    let decline_events = decline_decision.ui_events();
    assert_eq!(decline_events.len(), 2);
    assert!(matches!(decline_events[0], WsUiEvent::StreamDelta(_)));
    assert!(matches!(decline_events[1], WsUiEvent::ApprovalBlocked(_)));
}

#[test]
fn approve_all_accepts_both_cua_and_non_cua_mcp_elicitations() {
    let ctx = sample_ctx();

    let non_cua_params = json!({
        "serverName": "notion_mcp",
        "mode": "form",
        "message": "Allow Notion MCP to create page?",
        "_meta": { "connector_id": "notion" }
    });

    let decision = evaluate_elicitation(ElicitationPolicy::ApproveAll, &non_cua_params, &ctx);
    assert!(decision.is_accepted());
    assert_eq!(
        decision.rpc_result,
        json!({
            "action": "accept",
            "content": {},
            "_meta": { "persist": "session" }
        })
    );
    assert!(decision.approval_blocked.is_none());
    assert_eq!(decision.status_delta.kind, StreamDeltaKind::Status);
    assert_eq!(decision.status_delta.is_error, Some(false));
    assert!(decision.status_delta.delta.contains("approve_all"));

    // CUA also accepted under ApproveAll
    let cua_only_server = json!({ "serverName": "cua_repl" });
    let cua_decision = evaluate_elicitation(ElicitationPolicy::ApproveAll, &cua_only_server, &ctx);
    assert!(cua_decision.is_accepted());
    assert!(cua_decision.approval_blocked.is_none());
}

#[test]
fn deny_all_declines_even_computer_use_and_emits_approval_blocked() {
    let ctx = ElicitationRequestContext::new("chatgpt", "", Some("room-deny".to_string()), None);

    let cua_envelope = json!({
        "id": "req-77",
        "method": "mcpServer/elicitation/request",
        "params": {
            "threadId": "thread-from-params",
            "serverName": "cua_repl",
            "message": "Allow Computer Use to use \"Google Chrome\"?",
            "_meta": { "connector_id": "computer-use" }
        }
    });

    let parsed = parse_elicitation_request(&cua_envelope);
    assert!(parsed.is_computer_use());

    let decision = evaluate_parsed_elicitation(ElicitationPolicy::DenyAll, parsed, &ctx);
    assert!(!decision.is_accepted());
    assert_eq!(decision.rpc_result, json!({ "action": "decline" }));
    assert_eq!(
        decision.build_jsonrpc_response(json!("req-77")),
        json!({
            "jsonrpc": "2.0",
            "id": "req-77",
            "result": { "action": "decline" }
        })
    );
    // Falls back to `threadId` from params when context `session_id` is empty
    assert_eq!(decision.status_delta.session_id, "thread-from-params");
    assert_eq!(decision.status_delta.is_error, Some(true));
    assert!(decision.status_delta.delta.contains("deny_all"));

    let blocked = decision
        .approval_blocked
        .expect("DenyAll must emit ApprovalBlockedPayload");
    assert_eq!(blocked.session_id, "thread-from-params");
    assert_eq!(blocked.room_id.as_deref(), Some("room-deny"));
    assert_eq!(blocked.request_id.as_deref(), Some("req-77"));
    assert!(blocked.reason.contains("computer-use"));
}

#[test]
fn malformed_payloads_never_panic_and_always_decline_safely() {
    let ctx = sample_ctx();

    let malformed_cases = [
        json!(null),
        json!("not-an-object"),
        json!(42),
        json!([1, 2, 3]),
        json!({}),
        json!({ "serverName": 123, "_meta": "wrong-type" }),
        json!({ "id": 5, "method": "mcpServer/elicitation/request", "params": "not-an-object" }),
        json!({ "id": 6, "method": "item/commandExecution/requestApproval", "params": { "serverName": "cua_repl" } }),
    ];

    for policy in [
        ElicitationPolicy::ApproveComputerUse,
        ElicitationPolicy::ApproveAll,
        ElicitationPolicy::DenyAll,
    ] {
        for bad in &malformed_cases {
            let decision = evaluate_elicitation(policy, bad, &ctx);
            assert!(
                decision.request.is_malformed,
                "expected malformed for {bad}"
            );
            assert!(!decision.request.is_computer_use());
            assert!(!decision.is_accepted());
            assert_eq!(decision.rpc_result, json!({ "action": "decline" }));
            assert_eq!(decision.status_delta.kind, StreamDeltaKind::Status);
            assert_eq!(decision.status_delta.is_error, Some(true));
            assert!(decision.approval_blocked.is_some());
        }
    }
}
