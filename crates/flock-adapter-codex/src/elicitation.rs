//! MCP elicitation (`mcpServer/elicitation/request`) parser, Computer Use (`computer-use` /
//! `cua_repl`) classifier, and Flock approval policy evaluator for `codex app-server`.
//!
//! Zero-Interference Invariant:
//! - Evaluates communication and MCP tool elicitation approval routing only.
//! - Never inspects, mutates, or emits model, provider, API key, config, or preset settings.

use flock_core::{
    ApprovalBlockedPayload, ElicitationPolicy, StreamDeltaKind, StreamDeltaPayload, WsUiEvent,
};
use serde_json::{Map, Value, json};

/// JSON-RPC server-to-client request method emitted by `codex app-server` when an MCP server
/// requests interactive elicitation approval (including Computer Use app access).
pub const MCP_ELICITATION_REQUEST_METHOD: &str = "mcpServer/elicitation/request";

/// Canonical connector identifier used by OpenAI Computer Use in `params._meta.connector_id`.
pub const COMPUTER_USE_CONNECTOR_ID: &str = "computer-use";

/// Returns `true` when `connector_id` identifies OpenAI Computer Use (`computer-use`,
/// `computer_use`, `unified-computer-use`, `unified_computer_use`), case-insensitively.
pub fn is_computer_use_connector(connector_id: &str) -> bool {
    matches!(
        connector_id.trim().to_ascii_lowercase().as_str(),
        "computer-use" | "computer_use" | "unified-computer-use" | "unified_computer_use"
    )
}

/// Returns `true` when `server_name` identifies the Computer Use MCP server (`cua_repl`,
/// `cua-repl`, `computer-use`, `computer_use`, `unified-computer-use`, `unified_computer_use`),
/// case-insensitively.
pub fn is_computer_use_server_name(server_name: &str) -> bool {
    is_computer_use_connector(server_name)
        || matches!(
            server_name.trim().to_ascii_lowercase().as_str(),
            "cua_repl" | "cua-repl"
        )
}

/// Normalized fields extracted from an incoming `mcpServer/elicitation/request` payload
/// (accepting either the inner `params` object or the full JSON-RPC request envelope).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedElicitationRequest {
    /// JSON-RPC `id` stringified when a full JSON-RPC request envelope was supplied.
    pub rpc_id: Option<String>,
    /// Codex thread ID (`threadId` / `thread_id`).
    pub thread_id: Option<String>,
    /// Codex turn ID (`turnId` / `turn_id`).
    pub turn_id: Option<String>,
    /// MCP server name (`serverName` / `server_name`), e.g. `"cua_repl"`.
    pub server_name: Option<String>,
    /// Connector identifier from `_meta.{connector_id, connectorId, app_connector_id, appConnectorId}`
    /// or top-level equivalents, e.g. `"computer-use"`.
    pub connector_id: Option<String>,
    /// Human-readable connector display name (`_meta.{connector_name, connectorName}`).
    pub connector_name: Option<String>,
    /// Underlying MCP tool name (`_meta.{tool_name, toolName}`), e.g. `"get_app"`.
    pub tool_name: Option<String>,
    /// Optional target application extracted from `_meta.tool_params_display` or `_meta.tool_params.app`
    /// (e.g. `"Google Chrome"` or `"com.google.Chrome"`).
    pub target_app: Option<String>,
    /// Elicitation mode (`"form"`, `"openai/form"`, `"openaiForm"`, `"url"`, `"openai/userVerification"`, etc.).
    pub mode: Option<String>,
    /// Human-readable elicitation prompt (`message`, or fallback to `title`/`description` or `url`).
    pub message: Option<String>,
    /// Optional elicitation correlation ID (`elicitationId` / `elicitation_id`).
    pub elicitation_id: Option<String>,
    /// `true` when the payload is not a valid JSON object, carries a mismatched JSON-RPC method,
    /// or contains no recognizable elicitation identity/message fields.
    pub is_malformed: bool,
}

impl ParsedElicitationRequest {
    /// Returns `true` if this request is well-formed and originates from the Computer Use (CUA)
    /// connector or `cua_repl` MCP server.
    pub fn is_computer_use(&self) -> bool {
        !self.is_malformed
            && (self
                .connector_id
                .as_deref()
                .is_some_and(is_computer_use_connector)
                || self
                    .server_name
                    .as_deref()
                    .is_some_and(is_computer_use_server_name))
    }

    /// Formats a concise source label for live audit status deltas and blocked alerts.
    pub fn source_label(&self) -> String {
        if self.is_malformed {
            return "malformed-elicitation".to_string();
        }
        match (self.connector_id.as_deref(), self.server_name.as_deref()) {
            (Some(cid), Some(srv)) if !cid.eq_ignore_ascii_case(srv) => format!("{cid} ({srv})"),
            (Some(cid), _) => cid.to_string(),
            (None, Some(srv)) => srv.to_string(),
            (None, None) => "unknown-mcp-server".to_string(),
        }
    }
}

/// Flock routing context attached to an active `codex app-server` turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElicitationRequestContext {
    pub peer_id: String,
    pub session_id: String,
    pub room_id: Option<String>,
    pub message_id: Option<String>,
    pub request_id: Option<String>,
}

impl ElicitationRequestContext {
    pub fn new(
        peer_id: impl Into<String>,
        session_id: impl Into<String>,
        room_id: Option<String>,
        message_id: Option<String>,
    ) -> Self {
        Self {
            peer_id: peer_id.into(),
            session_id: session_id.into(),
            room_id,
            message_id,
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        let id = request_id.into();
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            self.request_id = Some(trimmed.to_string());
        }
        self
    }
}

/// Action chosen by [`evaluate_elicitation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElicitationAction {
    Accept,
    Decline,
}

/// Structured elicitation policy decision containing the JSON-RPC `result` payload to write back
/// to `codex app-server` `stdin` plus Flock live-stream audit and blocked-approval notifications.
#[derive(Debug, Clone)]
pub struct ElicitationDecision {
    pub action: ElicitationAction,
    pub request: ParsedElicitationRequest,
    /// Exact JSON-RPC `result` value (`{"action":"accept","content":{},"_meta":{"persist":"session"}}`
    /// or `{"action":"decline"}`).
    pub rpc_result: Value,
    /// Live room audit notification (`StreamDeltaKind::Status`).
    pub status_delta: StreamDeltaPayload,
    /// Present (`Some`) whenever the elicitation was declined or malformed.
    pub approval_blocked: Option<ApprovalBlockedPayload>,
}

impl ElicitationDecision {
    /// Returns `true` when the elicitation request was auto-accepted.
    pub fn is_accepted(&self) -> bool {
        self.action == ElicitationAction::Accept
    }

    /// Wraps `self.rpc_result` into a complete JSON-RPC 2.0 response envelope echoing `request_id`.
    pub fn build_jsonrpc_response(&self, request_id: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": self.rpc_result,
        })
    }

    /// Collects the [`WsUiEvent`] notifications to broadcast to Flock's UI bus (`StreamDelta`
    /// always, followed by `ApprovalBlocked` when declined).
    pub fn ui_events(&self) -> Vec<WsUiEvent> {
        let mut events = vec![WsUiEvent::StreamDelta(self.status_delta.clone())];
        if let Some(ref blocked) = self.approval_blocked {
            events.push(WsUiEvent::ApprovalBlocked(blocked.clone()));
        }
        events
    }
}

/// Parses an incoming `mcpServer/elicitation/request` payload.
///
/// Accepts either:
/// - the `params` JSON object directly, or
/// - the full JSON-RPC request envelope `{"id": ..., "method": "mcpServer/elicitation/request", "params": {...}}`.
///
/// Tolerates both `camelCase` (`serverName`, `threadId`, `connectorId`) and `snake_case`
/// (`server_name`, `thread_id`, `connector_id`) as well as nested `_meta` fields emitted by
/// `codex app-server`. Never panics on malformed input.
pub fn parse_elicitation_request(params_or_envelope: &Value) -> ParsedElicitationRequest {
    let Some(top_obj) = params_or_envelope.as_object() else {
        return ParsedElicitationRequest {
            is_malformed: true,
            ..Default::default()
        };
    };

    // Detect full JSON-RPC request envelope vs direct `params` object.
    let is_envelope = top_obj.contains_key("params")
        && (top_obj.contains_key("method") || top_obj.contains_key("id"))
        && !top_obj.contains_key("serverName")
        && !top_obj.contains_key("server_name");

    let mut rpc_id = None;
    let params_obj = if is_envelope {
        rpc_id = top_obj.get("id").and_then(stringify_rpc_id);
        if let Some(method) = top_obj.get("method").and_then(Value::as_str)
            && method.trim() != MCP_ELICITATION_REQUEST_METHOD
        {
            return ParsedElicitationRequest {
                rpc_id,
                is_malformed: true,
                ..Default::default()
            };
        }
        let Some(inner) = top_obj.get("params").and_then(Value::as_object) else {
            return ParsedElicitationRequest {
                rpc_id,
                is_malformed: true,
                ..Default::default()
            };
        };
        inner
    } else {
        top_obj
    };

    let meta_obj = params_obj
        .get("_meta")
        .or_else(|| params_obj.get("meta"))
        .and_then(Value::as_object);

    let thread_id = first_str(params_obj, &["threadId", "thread_id"]);
    let turn_id = first_str(params_obj, &["turnId", "turn_id"]);
    let server_name = first_str(params_obj, &["serverName", "server_name", "server"]);

    let connector_keys = &[
        "connector_id",
        "connectorId",
        "app_connector_id",
        "appConnectorId",
    ];
    let connector_id = meta_obj
        .and_then(|m| first_str(m, connector_keys))
        .or_else(|| first_str(params_obj, connector_keys));

    let connector_name_keys = &["connector_name", "connectorName"];
    let connector_name = meta_obj
        .and_then(|m| first_str(m, connector_name_keys))
        .or_else(|| first_str(params_obj, connector_name_keys));

    let tool_name_keys = &["tool_name", "toolName"];
    let tool_name = meta_obj
        .and_then(|m| first_str(m, tool_name_keys))
        .or_else(|| first_str(params_obj, tool_name_keys));

    let target_app = meta_obj.and_then(extract_target_app);

    let mode = first_str(params_obj, &["mode"]);
    let elicitation_id = first_str(params_obj, &["elicitationId", "elicitation_id"]);
    let message = extract_elicitation_message(params_obj);

    let has_identity_or_prompt = server_name.is_some()
        || connector_id.is_some()
        || message.is_some()
        || mode.is_some()
        || elicitation_id.is_some();

    ParsedElicitationRequest {
        rpc_id,
        thread_id,
        turn_id,
        server_name,
        connector_id,
        connector_name,
        tool_name,
        target_app,
        mode,
        message,
        elicitation_id,
        is_malformed: !has_identity_or_prompt,
    }
}

/// Parses `params_or_envelope` and evaluates it against `policy` in one step.
pub fn evaluate_elicitation(
    policy: ElicitationPolicy,
    params_or_envelope: &Value,
    ctx: &ElicitationRequestContext,
) -> ElicitationDecision {
    let parsed = parse_elicitation_request(params_or_envelope);
    evaluate_parsed_elicitation(policy, parsed, ctx)
}

/// Evaluates an already-parsed [`ParsedElicitationRequest`] against [`ElicitationPolicy`].
///
/// Policy rules:
/// - Malformed payloads are always declined with an audit status and `ApprovalBlockedPayload`.
/// - [`ElicitationPolicy::ApproveComputerUse`] (default): auto-accepts Computer Use (`computer-use`
///   / `cua_repl`) with `persist: "session"`, and declines unknown/non-CUA MCP elicitations with
///   `ApprovalBlockedPayload` + status audit notification.
/// - [`ElicitationPolicy::ApproveAll`]: auto-accepts all well-formed MCP elicitations with
///   `persist: "session"`.
/// - [`ElicitationPolicy::DenyAll`]: declines all MCP elicitations with `ApprovalBlockedPayload`
///   + status audit notification.
pub fn evaluate_parsed_elicitation(
    policy: ElicitationPolicy,
    request: ParsedElicitationRequest,
    ctx: &ElicitationRequestContext,
) -> ElicitationDecision {
    let should_accept = if request.is_malformed {
        false
    } else {
        match policy {
            ElicitationPolicy::ApproveComputerUse => request.is_computer_use(),
            ElicitationPolicy::ApproveAll => true,
            ElicitationPolicy::DenyAll => false,
        }
    };

    let effective_session_id = if !ctx.session_id.trim().is_empty() {
        ctx.session_id.clone()
    } else {
        request.thread_id.clone().unwrap_or_default()
    };

    let effective_request_id = ctx
        .request_id
        .clone()
        .or_else(|| request.rpc_id.clone())
        .or_else(|| request.elicitation_id.clone());

    let source = request.source_label();
    let detail_suffix = format_detail_suffix(&request);
    let effective_tool = request
        .tool_name
        .clone()
        .or_else(|| request.server_name.clone())
        .or_else(|| request.connector_id.clone());

    if should_accept {
        let audit_msg = format!(
            "Auto-approved MCP elicitation [{source}] (policy={policy}){detail_suffix}"
        );
        let status_delta = StreamDeltaPayload {
            peer_id: ctx.peer_id.clone(),
            session_id: effective_session_id,
            room_id: ctx.room_id.clone(),
            message_id: ctx.message_id.clone(),
            kind: StreamDeltaKind::Status,
            delta: audit_msg,
            call_id: effective_request_id,
            tool_name: effective_tool,
            tool_input: request.target_app.clone(),
            tool_output: None,
            is_error: Some(false),
        };
        ElicitationDecision {
            action: ElicitationAction::Accept,
            request,
            rpc_result: json!({
                "action": "accept",
                "content": {},
                "_meta": {
                    "persist": "session"
                }
            }),
            status_delta,
            approval_blocked: None,
        }
    } else {
        let reason = if request.is_malformed {
            "Declined malformed MCP elicitation request payload".to_string()
        } else {
            format!(
                "Declined MCP elicitation [{source}] (policy={policy}){detail_suffix}"
            )
        };

        let status_delta = StreamDeltaPayload {
            peer_id: ctx.peer_id.clone(),
            session_id: effective_session_id.clone(),
            room_id: ctx.room_id.clone(),
            message_id: ctx.message_id.clone(),
            kind: StreamDeltaKind::Status,
            delta: reason.clone(),
            call_id: effective_request_id.clone(),
            tool_name: effective_tool,
            tool_input: request.target_app.clone(),
            tool_output: None,
            is_error: Some(true),
        };

        let approval_blocked = Some(ApprovalBlockedPayload {
            peer_id: ctx.peer_id.clone(),
            session_id: effective_session_id,
            room_id: ctx.room_id.clone(),
            reason,
            request_id: effective_request_id,
        });

        ElicitationDecision {
            action: ElicitationAction::Decline,
            request,
            rpc_result: json!({
                "action": "decline"
            }),
            status_delta,
            approval_blocked,
        }
    }
}

fn first_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn stringify_rpc_id(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_target_app(meta: &Map<String, Value>) -> Option<String> {
    if let Some(arr) = meta
        .get("tool_params_display")
        .or_else(|| meta.get("toolParamsDisplay"))
        .and_then(Value::as_array)
    {
        for entry in arr {
            if let Some(obj) = entry.as_object() {
                let is_app = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("app"));
                if is_app
                    && let Some(val) = first_str(obj, &["value", "display_value", "displayValue"])
                {
                    return Some(val);
                }
            }
        }
    }

    if let Some(tp) = meta
        .get("tool_params")
        .or_else(|| meta.get("toolParams"))
        .and_then(Value::as_object)
        && let Some(app) = first_str(tp, &["app", "bundle_id", "bundleId"])
    {
        return Some(app);
    }

    None
}

fn extract_elicitation_message(params: &Map<String, Value>) -> Option<String> {
    if let Some(msg) = first_str(params, &["message", "prompt", "reason"]) {
        return Some(msg);
    }

    // `mode: "openai/userVerification"` carries `title` + `description` instead of `message`.
    let title = first_str(params, &["title"]);
    let description = first_str(params, &["description"]);
    match (title, description) {
        (Some(t), Some(d)) => return Some(format!("{t}: {d}")),
        (Some(t), None) => return Some(t),
        (None, Some(d)) => return Some(d),
        (None, None) => {}
    }

    // `mode: "url"` fallback when `message` was empty.
    first_str(params, &["url"])
}

fn format_detail_suffix(req: &ParsedElicitationRequest) -> String {
    match (req.message.as_deref(), req.target_app.as_deref()) {
        (Some(msg), _) => format!(": {msg}"),
        (None, Some(app)) => format!(" (app={app})"),
        (None, None) => String::new(),
    }
}
