//! Bidirectional stdio JSON-RPC transport for `codex app-server`.
//!
//! Unlike one-way `codex exec --json`, `codex app-server` lets Codex send *server -> client
//! requests* (messages carrying both `id` and `method`) such as `mcpServer/elicitation/request`
//! when `cua_repl` / Computer Use asks for permission to drive an app. Flock answers those over
//! the child's stdin instead of the turn failing with "Computer Use was not approved".
//!
//! Wire format (verified against `codex-cli 0.174.0-alpha` / ChatGPT.app bundled CLI):
//! - Newline-delimited JSON objects on stdin/stdout. Codex omits `"jsonrpc":"2.0"` on output and
//!   tolerates it on input (we send it for strict JSON-RPC 2.0 compliance).
//! - Lifecycle: `initialize` -> `initialized` (notification) -> `thread/start` | `thread/resume`
//!   -> `turn/start` -> streamed notifications (`item/*`, `error`, ...) -> `turn/completed`.
//! - Closing stdin makes `codex app-server` exit; we additionally kill it after a short grace
//!   period so it can never linger as an orphan daemon.
//!
//! The child receives only `app-server` on argv. Model and permission overrides apply to
//! individual thread requests only when configured. Local configuration stays untouched.

use crate::cli_stream::{
    CodexCliMode, CodexCliRunOutcome, extract_any_text, first_non_empty_excerpt,
    is_codex_active_writer_conflict, is_nonfatal_codex_config_warning, spawn_bounded_stderr_drain,
    terminate_process_tree,
};
use crate::elicitation::{ElicitationDecision, evaluate_elicitation, parse_elicitation_request};
use crate::layout::{is_windows_batch_file, unwrap_windows_cmd_shim};
use flock_core::subprocess::{
    ProcessGroupGuard, configure_isolated_process_group, scrub_flock_internal_env,
};
use flock_core::{
    ApprovalBlockedPayload, CodexPermissionMode, ElicitationPolicy, FlockError,
    RoomApprovalDecision, RoomApprovalKind, RoomApprovalScope, StreamDeltaKind, StreamDeltaPayload,
    WsUiEvent,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::broadcast;
use tokio::time::Instant;

/// Default budget for the `initialize` response. A slow startup can be retried safely.
pub const DEFAULT_APP_SERVER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// Grace period between closing the child's stdin and force-killing `codex app-server`.
pub const APP_SERVER_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Canonical connector identifier used by Codex Computer Use (`_meta.connector_id`).
pub use crate::elicitation::COMPUTER_USE_CONNECTOR_ID;

/// JSON-RPC method of MCP elicitation server -> client requests.
pub const METHOD_MCP_ELICITATION_REQUEST: &str = crate::elicitation::MCP_ELICITATION_REQUEST_METHOD;

const INITIALIZE_ID: i64 = 1;
const THREAD_ID: i64 = 2;
const TURN_ID: i64 = 3;

// ============================================================================
// Request builders (public for Zero-Interference assertions in tests)
// ============================================================================

/// argv for the `codex app-server` child (stdio transport is the default).
pub fn build_app_server_args() -> Vec<String> {
    vec!["app-server".to_string()]
}

/// `initialize` request params.
pub fn build_initialize_params() -> Value {
    json!({
        "clientInfo": {
            "name": "flock",
            "title": "Flock",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

/// Returns `(method, params)` for `thread/start` (new) or `thread/resume` (existing).
///
/// Per-invocation model override: only includes `model` when explicitly provided;
/// never modifies local config files. Only sets `approvalPolicy: "never"` and
/// `sandbox: "danger-full-access"` when `skip_permissions` is explicitly `true`.
pub fn build_thread_request(mode: &CodexCliMode, skip_permissions: bool) -> (&'static str, Value) {
    build_thread_request_with_model(mode, skip_permissions, None)
}

pub fn build_thread_request_with_model(
    mode: &CodexCliMode,
    skip_permissions: bool,
    model: Option<&str>,
) -> (&'static str, Value) {
    build_thread_request_with_permission_mode(mode, skip_permissions.into(), model)
}

pub fn build_thread_request_with_permission_mode(
    mode: &CodexCliMode,
    permission_mode: CodexPermissionMode,
    model: Option<&str>,
) -> (&'static str, Value) {
    let mut params = serde_json::Map::new();
    if let Some(cwd) = mode.cwd() {
        params.insert("cwd".to_string(), Value::String(cwd.to_string()));
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("model".to_string(), Value::String(m.to_string()));
    }
    match permission_mode {
        CodexPermissionMode::Default => {}
        CodexPermissionMode::Never => {
            params.insert("approvalPolicy".into(), json!("never"));
        }
        CodexPermissionMode::ApproveForMe => {
            params.insert("approvalPolicy".into(), json!("on-request"));
            params.insert("approvalsReviewer".into(), json!("auto_review"));
            params.insert("sandbox".into(), json!("workspace-write"));
        }
        CodexPermissionMode::DangerouslyBypass => {
            params.insert("approvalPolicy".into(), json!("never"));
            params.insert("sandbox".into(), json!("danger-full-access"));
        }
    }
    match mode {
        CodexCliMode::New { .. } => ("thread/start", Value::Object(params)),
        CodexCliMode::Resume { session_id, .. } => {
            params.insert(
                "threadId".to_string(),
                Value::String(session_id.trim().to_string()),
            );
            // Avoid hydrating (potentially huge) full turn history into a single stdout line.
            params.insert("excludeTurns".to_string(), Value::Bool(true));
            ("thread/resume", Value::Object(params))
        }
    }
}

/// `turn/start` request params carrying the formatted Flock prompt as a text input item.
pub fn build_turn_start_params(thread_id: &str, prompt: &str) -> Value {
    json!({
        "threadId": thread_id,
        "input": [{ "type": "text", "text": prompt }],
    })
}

fn rpc_request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn rpc_notification(method: &str) -> Value {
    json!({ "jsonrpc": "2.0", "method": method })
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: &Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

// ============================================================================
// Elicitation hook
// ============================================================================

/// Context for resolving one `mcpServer/elicitation/request` (shared with [`crate::elicitation`]).
pub use crate::elicitation::ElicitationRequestContext;

/// Decision for one elicitation request.
#[derive(Debug, Clone)]
pub struct ElicitationResolution {
    /// Exact JSON-RPC `result` written back to Codex, e.g.
    /// `{"action":"accept","content":{},"_meta":{"persist":"session"}}` or `{"action":"decline"}`.
    pub result: Value,
    /// Optional audit event broadcast as [`WsUiEvent::StreamDelta`] (`StreamDeltaKind::Status`).
    pub audit: Option<StreamDeltaPayload>,
    /// Optional [`WsUiEvent::ApprovalBlocked`] emitted when the request was declined.
    pub blocked: Option<ApprovalBlockedPayload>,
}

impl From<ElicitationDecision> for ElicitationResolution {
    fn from(d: ElicitationDecision) -> Self {
        Self {
            result: d.rpc_result,
            audit: Some(d.status_delta),
            blocked: d.approval_blocked,
        }
    }
}

/// Pluggable policy for answering MCP elicitation requests. Closures
/// `Fn(&Value, &ElicitationRequestContext) -> ElicitationResolution` implement this trait
/// automatically; [`PolicyElicitationHandler`] applies a peer's [`ElicitationPolicy`].
pub trait ElicitationHandler: Send + Sync {
    fn resolve(&self, params: &Value, ctx: &ElicitationRequestContext) -> ElicitationResolution;

    /// Returns the configured [`ElicitationPolicy`] when backed by policy evaluation,
    /// so interactive approval routing can respect explicit `DenyAll` without prompting.
    fn policy(&self) -> Option<ElicitationPolicy> {
        None
    }
}

impl<F> ElicitationHandler for F
where
    F: Fn(&Value, &ElicitationRequestContext) -> ElicitationResolution + Send + Sync,
{
    fn resolve(&self, params: &Value, ctx: &ElicitationRequestContext) -> ElicitationResolution {
        self(params, ctx)
    }
}

/// Applies Flock's per-peer [`ElicitationPolicy`] (`peer.permissions.elicitation_policy`) via
/// [`crate::elicitation::evaluate_elicitation`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PolicyElicitationHandler {
    pub policy: ElicitationPolicy,
}

impl PolicyElicitationHandler {
    pub fn new(policy: ElicitationPolicy) -> Self {
        Self { policy }
    }
}

impl ElicitationHandler for PolicyElicitationHandler {
    fn resolve(&self, params: &Value, ctx: &ElicitationRequestContext) -> ElicitationResolution {
        evaluate_elicitation(self.policy, params, ctx).into()
    }

    fn policy(&self) -> Option<ElicitationPolicy> {
        Some(self.policy)
    }
}

/// Built-in default ([`ElicitationPolicy::ApproveComputerUse`]): auto-accept Computer Use
/// (`computer-use` / `cua_repl`) for the session, decline everything else with `ApprovalBlocked`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultElicitationHandler;

impl ElicitationHandler for DefaultElicitationHandler {
    fn resolve(&self, params: &Value, ctx: &ElicitationRequestContext) -> ElicitationResolution {
        PolicyElicitationHandler::new(ElicitationPolicy::ApproveComputerUse).resolve(params, ctx)
    }

    fn policy(&self) -> Option<ElicitationPolicy> {
        Some(ElicitationPolicy::ApproveComputerUse)
    }
}

/// Request payload forwarded to an [`InteractiveApprovalCallback`] when a Codex `app-server`
/// approval RPC cannot be auto-resolved by policy or `skip_permissions`.
#[derive(Debug, Clone)]
pub struct InteractiveApprovalRequest {
    pub rpc_id: String,
    pub method: String,
    pub kind: RoomApprovalKind,
    pub title: String,
    pub detail: String,
    pub payload: Value,
    pub ctx: ElicitationRequestContext,
}

/// User decision returned by an [`InteractiveApprovalCallback`].
#[derive(Debug, Clone)]
pub struct InteractiveApprovalResponse {
    pub decision: RoomApprovalDecision,
    pub note: Option<String>,
    pub scope: RoomApprovalScope,
}

/// Optional async callback suspending a `codex app-server` approval RPC until the room user
/// approves, denies, or the approval request times out (`None` -> safe decline).
pub type InteractiveApprovalCallback = Arc<
    dyn Fn(
            InteractiveApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = Option<InteractiveApprovalResponse>> + Send>>
        + Send
        + Sync,
>;

/// `{"action":"accept","content":{},"_meta":{"persist":"session"}}`
pub fn elicitation_accept_session_result() -> Value {
    json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } })
}

/// `{"action":"decline"}`
pub fn elicitation_decline_result() -> Value {
    json!({ "action": "decline" })
}

/// Best-effort connector / MCP server id of an elicitation request (`_meta.connector_id`
/// first, then `serverName`).
pub fn elicitation_connector_id(params: &Value) -> Option<String> {
    let parsed = parse_elicitation_request(params);
    parsed.connector_id.or(parsed.server_name)
}

/// Returns `true` when the elicitation originates from Codex Computer Use (`_meta.connector_id`
/// `computer-use` / `unified-computer-use`, or MCP server `cua_repl`).
pub fn is_computer_use_elicitation(params: &Value) -> bool {
    parse_elicitation_request(params).is_computer_use()
}

fn status_delta(
    ctx: &ElicitationRequestContext,
    text: String,
    is_error: Option<bool>,
) -> StreamDeltaPayload {
    StreamDeltaPayload {
        peer_id: ctx.peer_id.clone(),
        session_id: ctx.session_id.clone(),
        room_id: ctx.room_id.clone(),
        message_id: ctx.message_id.clone(),
        kind: StreamDeltaKind::Status,
        delta: text,
        call_id: None,
        tool_name: None,
        tool_input: None,
        tool_output: None,
        is_error,
    }
}

// ============================================================================
// Server -> client request routing
// ============================================================================

/// Response line plus UI events produced for one server -> client request.
#[derive(Debug, Clone)]
pub struct ServerRequestReply {
    /// Full JSON-RPC response object (`{"id":..,"result":..}` or `{"id":..,"error":..}`).
    pub response: Value,
    pub events: Vec<WsUiEvent>,
}

fn summarize_approval_detail(params: &Value) -> String {
    params
        .get("command")
        .or_else(|| params.get("reason"))
        .or_else(|| params.get("message"))
        .map(extract_any_text)
        .map(|s| s.trim().chars().take(400).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
}

fn build_interactive_approval_request(
    id: &Value,
    method: &str,
    params: &Value,
    ctx: &ElicitationRequestContext,
) -> Option<InteractiveApprovalRequest> {
    let (kind, title) = match method {
        METHOD_MCP_ELICITATION_REQUEST => {
            let parsed = parse_elicitation_request(params);
            if parsed.is_malformed {
                return None;
            }
            let title = format!("Codex elicitation: {}", parsed.source_label());
            let detail = parsed
                .message
                .clone()
                .or_else(|| parsed.target_app.clone())
                .unwrap_or_else(|| summarize_approval_detail(params));
            return Some(InteractiveApprovalRequest {
                rpc_id: id_to_string(id),
                method: method.to_string(),
                kind: RoomApprovalKind::Elicitation,
                title,
                detail,
                payload: params.clone(),
                ctx: ctx.clone(),
            });
        }
        "item/commandExecution/requestApproval" => {
            (RoomApprovalKind::Command, "Codex command approval".to_string())
        }
        "item/fileChange/requestApproval" => {
            (RoomApprovalKind::FileChange, "Codex file change approval".to_string())
        }
        "item/permissions/requestApproval" => {
            (RoomApprovalKind::Permissions, "Codex permissions approval".to_string())
        }
        _ => return None,
    };
    Some(InteractiveApprovalRequest {
        rpc_id: id_to_string(id),
        method: method.to_string(),
        kind,
        title,
        detail: summarize_approval_detail(params),
        payload: params.clone(),
        ctx: ctx.clone(),
    })
}

fn apply_interactive_decision(
    id: &Value,
    method: &str,
    params: &Value,
    ctx: &ElicitationRequestContext,
    resp: Option<InteractiveApprovalResponse>,
) -> ServerRequestReply {
    let approved = |reason: String| -> Vec<WsUiEvent> {
        vec![WsUiEvent::StreamDelta(status_delta(ctx, reason, None))]
    };
    let blocked = |reason: String| -> Vec<WsUiEvent> {
        vec![
            WsUiEvent::StreamDelta(status_delta(ctx, reason.clone(), Some(true))),
            WsUiEvent::ApprovalBlocked(ApprovalBlockedPayload {
                peer_id: ctx.peer_id.clone(),
                session_id: ctx.session_id.clone(),
                room_id: ctx.room_id.clone(),
                reason,
                request_id: ctx.request_id.clone(),
            }),
        ]
    };
    let suffix = match resp.as_ref().and_then(|r| r.note.as_deref()) {
        Some(n) if !n.trim().is_empty() => format!(" ({})", n.trim()),
        _ => String::new(),
    };
    match resp {
        Some(r) if r.decision == RoomApprovalDecision::Approve => {
            let is_session = r.scope == RoomApprovalScope::Session;
            match method {
                METHOD_MCP_ELICITATION_REQUEST => {
                    let result = if is_session {
                        elicitation_accept_session_result()
                    } else {
                        json!({ "action": "accept", "content": {} })
                    };
                    ServerRequestReply {
                        response: rpc_result(id, result),
                        events: approved(format!("User approved Codex MCP elicitation{suffix}")),
                    }
                }
                "item/commandExecution/requestApproval" => ServerRequestReply {
                    response: rpc_result(
                        id,
                        json!({ "decision": if is_session { "acceptForSession" } else { "accept" } }),
                    ),
                    events: approved(format!("User approved Codex command execution{suffix}")),
                },
                "item/fileChange/requestApproval" => ServerRequestReply {
                    response: rpc_result(
                        id,
                        json!({ "decision": if is_session { "acceptForSession" } else { "accept" } }),
                    ),
                    events: approved(format!("User approved Codex file change{suffix}")),
                },
                "item/permissions/requestApproval" => {
                    let granted = params
                        .get("permissions")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    ServerRequestReply {
                        response: rpc_result(
                            id,
                            json!({
                                "permissions": granted,
                                "scope": if is_session { "session" } else { "turn" },
                            }),
                        ),
                        events: approved(format!("User approved Codex additional permissions{suffix}")),
                    }
                }
                _ => unreachable!("interactive approval only invoked for the 4 supported RPCs"),
            }
        }
        other => {
            let reason_prefix = if other.is_some() {
                "User denied"
            } else {
                "Timed out waiting for approval of"
            };
            match method {
                METHOD_MCP_ELICITATION_REQUEST => ServerRequestReply {
                    response: rpc_result(id, elicitation_decline_result()),
                    events: blocked(format!("{reason_prefix} Codex MCP elicitation{suffix}")),
                },
                "item/commandExecution/requestApproval" => ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "decline" })),
                    events: blocked(format!("{reason_prefix} Codex command execution{suffix}")),
                },
                "item/fileChange/requestApproval" => ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "decline" })),
                    events: blocked(format!("{reason_prefix} Codex file change{suffix}")),
                },
                "item/permissions/requestApproval" => ServerRequestReply {
                    response: rpc_result(id, json!({ "permissions": {}, "scope": "turn" })),
                    events: blocked(format!("{reason_prefix} Codex additional permissions{suffix}")),
                },
                _ => unreachable!("interactive approval only invoked for the 4 supported RPCs"),
            }
        }
    }
}

/// Async counterpart of [`resolve_server_request`] that consults `interactive_approval` when
/// policy / `skip_permissions` neither auto-approves nor explicitly denies (`DenyAll`) a request
/// scoped to a Flock room.
pub async fn resolve_server_request_interactive(
    id: &Value,
    method: &str,
    params: &Value,
    ctx: &ElicitationRequestContext,
    handler: Option<&dyn ElicitationHandler>,
    skip_permissions: bool,
    interactive_approval: Option<&InteractiveApprovalCallback>,
) -> ServerRequestReply {
    let can_prompt = interactive_approval.is_some()
        && ctx
            .room_id
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty());

    if can_prompt {
        let should_prompt = match method {
            METHOD_MCP_ELICITATION_REQUEST => {
                let effective_policy = handler
                    .and_then(|h| h.policy())
                    .unwrap_or(ElicitationPolicy::ApproveComputerUse);
                let initial = match handler {
                    Some(h) => h.resolve(params, ctx),
                    None => DefaultElicitationHandler.resolve(params, ctx),
                };
                // Already auto-approved -> reply immediately without blocking.
                if initial.blocked.is_none() {
                    let mut events = Vec::new();
                    if let Some(audit) = initial.audit {
                        events.push(WsUiEvent::StreamDelta(audit));
                    }
                    return ServerRequestReply {
                        response: rpc_result(id, initial.result),
                        events,
                    };
                }
                // Respect explicit DenyAll; otherwise prompt the room if well-formed.
                effective_policy != ElicitationPolicy::DenyAll
                    && !parse_elicitation_request(params).is_malformed
            }
            "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval" => !skip_permissions,
            _ => false,
        };

        if should_prompt
            && let (Some(cb), Some(req)) = (
                interactive_approval,
                build_interactive_approval_request(id, method, params, ctx),
            )
        {
            let decision = cb(req).await;
            return apply_interactive_decision(id, method, params, ctx, decision);
        }
    }

    resolve_server_request(id, method, params, ctx, handler, skip_permissions)
}

/// Resolves any server -> client request so Codex is never left blocked waiting on stdin.
///
/// - `mcpServer/elicitation/request` -> `handler` (or [`DefaultElicitationHandler`]).
/// - Command / file-change / permission approvals -> approved when `skip_permissions` is `true`,
///   otherwise safe decline + `ApprovalBlocked`.
/// - `item/tool/requestUserInput` -> empty answers; `item/tool/call` -> unsupported tool result.
/// - Anything else -> JSON-RPC error `-32601`.
pub fn resolve_server_request(
    id: &Value,
    method: &str,
    params: &Value,
    ctx: &ElicitationRequestContext,
    handler: Option<&dyn ElicitationHandler>,
    skip_permissions: bool,
) -> ServerRequestReply {
    let approved = |reason: String| -> Vec<WsUiEvent> {
        vec![WsUiEvent::StreamDelta(status_delta(ctx, reason, None))]
    };
    let blocked = |reason: String| -> Vec<WsUiEvent> {
        vec![
            WsUiEvent::StreamDelta(status_delta(ctx, reason.clone(), Some(true))),
            WsUiEvent::ApprovalBlocked(ApprovalBlockedPayload {
                peer_id: ctx.peer_id.clone(),
                session_id: ctx.session_id.clone(),
                room_id: ctx.room_id.clone(),
                reason,
                request_id: ctx.request_id.clone(),
            }),
        ]
    };
    let describe = |verb: &str, label: &str| -> String {
        let detail = params
            .get("command")
            .or_else(|| params.get("reason"))
            .map(extract_any_text)
            .map(|s| s.trim().chars().take(200).collect::<String>())
            .filter(|s| !s.is_empty());
        match detail {
            Some(d) => format!("{verb} Codex {label} request in headless Flock dispatch: {d}"),
            None => format!("{verb} Codex {label} request in headless Flock dispatch"),
        }
    };

    match method {
        METHOD_MCP_ELICITATION_REQUEST => {
            let resolution = match handler {
                Some(h) => h.resolve(params, ctx),
                None => DefaultElicitationHandler.resolve(params, ctx),
            };
            let mut events = Vec::new();
            if let Some(audit) = resolution.audit {
                events.push(WsUiEvent::StreamDelta(audit));
            }
            if let Some(b) = resolution.blocked {
                events.push(WsUiEvent::ApprovalBlocked(b));
            }
            ServerRequestReply {
                response: rpc_result(id, resolution.result),
                events,
            }
        }
        "item/commandExecution/requestApproval" => {
            if skip_permissions {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "accept" })),
                    events: approved(describe("Auto-approved", "command execution approval")),
                }
            } else {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "decline" })),
                    events: blocked(describe("Declined", "command execution approval")),
                }
            }
        }
        "item/fileChange/requestApproval" => {
            if skip_permissions {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "accept" })),
                    events: approved(describe("Auto-approved", "file change approval")),
                }
            } else {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "decline" })),
                    events: blocked(describe("Declined", "file change approval")),
                }
            }
        }
        "execCommandApproval" => {
            if skip_permissions {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "approved" })),
                    events: approved(describe("Auto-approved", "command execution approval")),
                }
            } else {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "denied" })),
                    events: blocked(describe("Declined", "command execution approval")),
                }
            }
        }
        "applyPatchApproval" => {
            if skip_permissions {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "approved" })),
                    events: approved(describe("Auto-approved", "patch approval")),
                }
            } else {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "decision": "denied" })),
                    events: blocked(describe("Declined", "patch approval")),
                }
            }
        }
        "item/permissions/requestApproval" => {
            if skip_permissions {
                let granted = params
                    .get("permissions")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                ServerRequestReply {
                    response: rpc_result(
                        id,
                        json!({ "permissions": granted, "scope": "session" }),
                    ),
                    events: approved(describe("Auto-approved", "additional permissions")),
                }
            } else {
                ServerRequestReply {
                    response: rpc_result(id, json!({ "permissions": {}, "scope": "turn" })),
                    events: blocked(describe("Declined", "additional permissions")),
                }
            }
        }
        "item/tool/requestUserInput" => ServerRequestReply {
            response: rpc_result(id, json!({ "answers": {} })),
            events: vec![WsUiEvent::StreamDelta(status_delta(
                ctx,
                "Codex requested interactive user input; headless Flock dispatch answered with no input"
                    .to_string(),
                None,
            ))],
        },
        "item/tool/call" => ServerRequestReply {
            response: rpc_result(
                id,
                json!({
                    "success": false,
                    "errorMessage": "Flock headless dispatch does not provide client-side dynamic tools",
                }),
            ),
            events: Vec::new(),
        },
        other => ServerRequestReply {
            response: rpc_error(
                id,
                -32601,
                format!("Flock headless client does not support server request `{other}`"),
            ),
            events: Vec::new(),
        },
    }
}

// ============================================================================
// Notification -> StreamDelta mapping
// ============================================================================

/// Incremental mapper from `codex app-server` notifications to Flock [`StreamDeltaPayload`]s.
#[derive(Debug)]
pub struct AppServerEventMapper {
    peer_id: String,
    session_id: String,
    room_id: Option<String>,
    message_id: Option<String>,
    emitted_len_by_key: HashMap<String, usize>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
    agent_item_order: Vec<String>,
    agent_text_by_item: HashMap<String, String>,
    completed_agent_items: HashSet<String>,
    error_message: Option<String>,
}

impl AppServerEventMapper {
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
            emitted_len_by_key: HashMap::new(),
            started_tools: HashSet::new(),
            finished_tools: HashSet::new(),
            agent_item_order: Vec::new(),
            agent_text_by_item: HashMap::new(),
            completed_agent_items: HashSet::new(),
            error_message: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn set_session_id(&mut self, sid: impl Into<String>) {
        self.session_id = sid.into();
    }

    /// Last fatal (non-retrying) error reported via the `error` notification.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Final assistant reply: completed `agentMessage` items (falling back to streamed deltas).
    pub fn final_reply(&self) -> Option<String> {
        let parts: Vec<&str> = self
            .agent_item_order
            .iter()
            .filter_map(|id| self.agent_text_by_item.get(id))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    pub fn make_delta(&self, kind: StreamDeltaKind, delta: String) -> StreamDeltaPayload {
        StreamDeltaPayload {
            peer_id: self.peer_id.clone(),
            session_id: self.session_id.clone(),
            room_id: self.room_id.clone(),
            message_id: self.message_id.clone(),
            kind,
            delta,
            call_id: None,
            tool_name: None,
            tool_input: None,
            tool_output: None,
            is_error: None,
        }
    }

    fn push_stream_delta(
        &mut self,
        key: String,
        kind: StreamDeltaKind,
        delta: &str,
        out: &mut Vec<StreamDeltaPayload>,
    ) {
        if delta.is_empty() {
            return;
        }
        *self.emitted_len_by_key.entry(key).or_insert(0) += delta.len();
        out.push(self.make_delta(kind, delta.to_string()));
    }

    fn push_unseen_suffix(
        &mut self,
        key: String,
        kind: StreamDeltaKind,
        full_text: &str,
        out: &mut Vec<StreamDeltaPayload>,
    ) {
        let prev = self.emitted_len_by_key.get(&key).copied().unwrap_or(0);
        if full_text.len() > prev && full_text.is_char_boundary(prev) {
            let suffix = &full_text[prev..];
            if !suffix.is_empty() {
                self.emitted_len_by_key.insert(key, full_text.len());
                out.push(self.make_delta(kind, suffix.to_string()));
            }
        }
    }

    fn note_agent_item(&mut self, item_id: &str) {
        if !self.agent_text_by_item.contains_key(item_id) {
            self.agent_item_order.push(item_id.to_string());
            self.agent_text_by_item
                .insert(item_id.to_string(), String::new());
        }
    }

    /// Maps one server notification to zero or more stream deltas.
    pub fn handle_notification(&mut self, method: &str, params: &Value) -> Vec<StreamDeltaPayload> {
        let mut out = Vec::new();
        match method {
            "item/agentMessage/delta" => {
                let item_id = str_field(params, "itemId").unwrap_or("agent").to_string();
                let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
                if !self.completed_agent_items.contains(&item_id) {
                    self.note_agent_item(&item_id);
                    if let Some(acc) = self.agent_text_by_item.get_mut(&item_id) {
                        acc.push_str(delta);
                    }
                    self.push_stream_delta(
                        format!("msg-{item_id}"),
                        StreamDeltaKind::Text,
                        delta,
                        &mut out,
                    );
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                let item_id = str_field(params, "itemId").unwrap_or("reasoning");
                let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
                let key = if method == "item/reasoning/textDelta" {
                    format!("reason-text-{item_id}")
                } else {
                    format!("reason-summary-{item_id}")
                };
                self.push_stream_delta(key, StreamDeltaKind::Thinking, delta, &mut out);
            }
            "item/started" => {
                if let Some(item) = params.get("item") {
                    self.handle_item(item, false, &mut out);
                }
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    self.handle_item(item, true, &mut out);
                }
            }
            "error" => {
                let msg = params
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .or_else(|| params.get("message").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex app-server error")
                    .to_string();
                if !is_nonfatal_codex_config_warning(&msg) {
                    let will_retry = params
                        .get("willRetry")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !will_retry {
                        self.error_message = Some(msg.clone());
                    }
                    let mut delta = self.make_delta(StreamDeltaKind::Status, msg);
                    delta.is_error = Some(!will_retry);
                    out.push(delta);
                }
            }
            "warning" | "configWarning" | "deprecationNotice" | "guardianWarning" => {
                let msg = params
                    .get("message")
                    .or_else(|| params.get("summary"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !msg.is_empty() && !is_nonfatal_codex_config_warning(msg) {
                    out.push(self.make_delta(StreamDeltaKind::Status, msg.to_string()));
                }
            }
            _ => {}
        }
        out
    }

    fn handle_item(&mut self, item: &Value, completed: bool, out: &mut Vec<StreamDeltaPayload>) {
        let item_type = str_field(item, "type").unwrap_or("");
        let item_id = str_field(item, "id").unwrap_or(item_type).to_string();
        match item_type {
            "agentMessage" => {
                if !completed {
                    return;
                }
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                self.note_agent_item(&item_id);
                self.push_unseen_suffix(format!("msg-{item_id}"), StreamDeltaKind::Text, text, out);
                if !text.trim().is_empty() {
                    self.agent_text_by_item
                        .insert(item_id.clone(), text.to_string());
                }
                self.completed_agent_items.insert(item_id);
            }
            "reasoning" => {
                if !completed {
                    return;
                }
                let join = |key: &str| -> String {
                    item.get(key)
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default()
                };
                let summary = join("summary");
                let content = join("content");
                // Only backfill when nothing streamed for this item (avoid duplicate thinking).
                let streamed = self
                    .emitted_len_by_key
                    .get(&format!("reason-summary-{item_id}"))
                    .copied()
                    .unwrap_or(0)
                    + self
                        .emitted_len_by_key
                        .get(&format!("reason-text-{item_id}"))
                        .copied()
                        .unwrap_or(0);
                if streamed == 0 {
                    let text = if summary.trim().is_empty() {
                        content
                    } else {
                        summary
                    };
                    if !text.trim().is_empty() {
                        self.push_unseen_suffix(
                            format!("reason-summary-{item_id}"),
                            StreamDeltaKind::Thinking,
                            &text,
                            out,
                        );
                    }
                }
            }
            "commandExecution"
            | "mcpToolCall"
            | "dynamicToolCall"
            | "webSearch"
            | "fileChange"
            | "collabAgentToolCall"
            | "imageGeneration" => {
                let tool_name = tool_name_for_item(item_type, item);
                let tool_input = match item_type {
                    "commandExecution" => item.get("command"),
                    "webSearch" => item.get("query"),
                    "fileChange" => item.get("changes"),
                    "collabAgentToolCall" => item.get("prompt"),
                    "imageGeneration" => item.get("revisedPrompt"),
                    _ => item.get("arguments"),
                }
                .map(extract_any_text)
                .filter(|s| !s.trim().is_empty());

                if self.started_tools.insert(item_id.clone()) {
                    let mut delta = self.make_delta(StreamDeltaKind::ToolCall, String::new());
                    delta.call_id = Some(item_id.clone());
                    delta.tool_name = Some(tool_name.clone());
                    delta.tool_input = tool_input;
                    out.push(delta);
                }

                if completed && self.finished_tools.insert(item_id.clone()) {
                    let output = tool_output_for_item(item_type, item);
                    let mut delta = self.make_delta(StreamDeltaKind::ToolResult, String::new());
                    delta.call_id = Some(item_id);
                    delta.tool_name = Some(tool_name);
                    delta.tool_output = Some(output.unwrap_or_default());
                    delta.is_error = tool_is_error(item);
                    out.push(delta);
                }
            }
            _ => {}
        }
    }
}

fn str_field<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn tool_name_for_item(item_type: &str, item: &Value) -> String {
    match item_type {
        "commandExecution" => "shell".to_string(),
        "webSearch" => "web_search".to_string(),
        "fileChange" => "apply_patch".to_string(),
        "imageGeneration" => "image_generation".to_string(),
        "mcpToolCall" => {
            let tool = str_field(item, "tool").unwrap_or("mcp_tool");
            match str_field(item, "server") {
                Some(server) => format!("{server}.{tool}"),
                None => tool.to_string(),
            }
        }
        _ => str_field(item, "tool")
            .or_else(|| str_field(item, "name"))
            .unwrap_or(item_type)
            .to_string(),
    }
}

fn tool_output_for_item(item_type: &str, item: &Value) -> Option<String> {
    let non_empty = |s: String| (!s.trim().is_empty()).then_some(s);
    if let Some(msg) = item
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .filter(|e| !e.is_null())
        .map(extract_any_text)
        .and_then(non_empty)
    {
        return Some(msg);
    }
    match item_type {
        "commandExecution" => item
            .get("aggregatedOutput")
            .map(extract_any_text)
            .and_then(non_empty),
        "mcpToolCall" => item.get("result").filter(|r| !r.is_null()).and_then(|r| {
            let texts: Vec<String> = r
                .get("content")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("text").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if texts.is_empty() {
                non_empty(extract_any_text(r))
            } else {
                Some(texts.join("\n"))
            }
        }),
        "dynamicToolCall" => item
            .get("contentItems")
            .filter(|v| !v.is_null())
            .map(extract_any_text)
            .and_then(non_empty),
        "webSearch" => item
            .get("results")
            .filter(|v| !v.is_null())
            .map(extract_any_text)
            .and_then(non_empty),
        "fileChange" => item.get("status").map(extract_any_text).and_then(non_empty),
        "imageGeneration" => item
            .get("savedPath")
            .filter(|v| !v.is_null())
            .map(extract_any_text)
            .and_then(non_empty),
        _ => None,
    }
}

fn tool_is_error(item: &Value) -> Option<bool> {
    if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
        return Some(code != 0);
    }
    if item.get("error").is_some_and(|e| !e.is_null()) {
        return Some(true);
    }
    if let Some(success) = item.get("success").and_then(Value::as_bool) {
        return Some(!success);
    }
    item.get("status").and_then(Value::as_str).map(|s| {
        let s = s.to_ascii_lowercase();
        s == "failed" || s == "error" || s == "declined"
    })
}

// ============================================================================
// Transport runner
// ============================================================================

/// Failure modes of [`run_codex_app_server`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexAppServerError {
    /// Startup / handshake failed before any turn began (legacy CLI that rejects the
    /// `app-server` subcommand, mock script, unsupported protocol). Safe to fall back to
    /// `codex exec --json`.
    Unsupported(String),
    /// No `initialize` response in time. Retry through the delivery queue, without exec fallback.
    HandshakeTimeout(String),
    /// `thread/resume` / `turn/start` hit an active-writer / thread-store lock conflict. The
    /// caller should fall back to `codex queue --resume`.
    ActiveWriterConflict(String),
    /// Fatal failure after the turn was accepted (turn failed / interrupted / timed out /
    /// process died mid-turn). No fallback: the turn may already have side effects.
    Failed(String),
}

impl CodexAppServerError {
    pub fn message(&self) -> &str {
        match self {
            Self::Unsupported(m)
            | Self::HandshakeTimeout(m)
            | Self::ActiveWriterConflict(m)
            | Self::Failed(m) => m,
        }
    }
}

impl fmt::Display for CodexAppServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(m) => write!(f, "codex app-server unavailable: {m}"),
            Self::HandshakeTimeout(m) => {
                write!(f, "codex app-server handshake timed out (retryable). {m}")
            }
            Self::ActiveWriterConflict(m) => {
                write!(f, "codex app-server thread has an active writer: {m}")
            }
            Self::Failed(m) => write!(f, "codex app-server failed: {m}"),
        }
    }
}

impl std::error::Error for CodexAppServerError {}

impl From<CodexAppServerError> for FlockError {
    fn from(e: CodexAppServerError) -> Self {
        match e {
            CodexAppServerError::HandshakeTimeout(_) => {
                FlockError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, e))
            }
            _ => FlockError::Internal(e.to_string()),
        }
    }
}

/// Inputs for one `codex app-server` turn.
pub struct CodexAppServerRequest<'a, P = bool> {
    pub codex_bin: &'a Path,
    pub search_dirs: &'a [PathBuf],
    pub mode: &'a CodexCliMode,
    pub prompt: &'a str,
    pub peer_id: &'a str,
    pub initial_session_id: &'a str,
    pub room_id: Option<String>,
    pub message_id: Option<String>,
    pub ui_tx: Option<&'a broadcast::Sender<WsUiEvent>>,
    /// Fired once upon a successful `initialize` response, before opening the thread.
    pub on_handshake_complete: Option<&'a (dyn Fn() + Send + Sync)>,
    /// Fired as soon as the real Codex `thread.id` is known (before the turn runs).
    pub on_session_discovered: Option<&'a (dyn Fn(&str) + Send + Sync)>,
    /// Elicitation policy; `None` uses [`DefaultElicitationHandler`].
    pub elicitation_handler: Option<&'a dyn ElicitationHandler>,
    /// Optional interactive room approval callback for bidirectional approval RPCs.
    pub interactive_approval: Option<&'a InteractiveApprovalCallback>,
    /// Overall wall-clock budget for the whole turn.
    pub timeout: Duration,
    /// Budget for the `initialize` response.
    pub handshake_timeout: Duration,
    /// Accept legacy bool literals or the resolved CodexPermissionMode. Only a full
    /// bypass authorizes the adapter to approve incoming tool requests itself.
    pub skip_permissions: P,
    /// Optional per-invocation model override passed on `thread/start` / `thread/resume`.
    pub model: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Initializing,
    OpeningThread,
    StartingTurn,
    Running,
}

enum RpcMessage {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        result: Value,
    },
    Error {
        id: Value,
        error: Value,
    },
}

fn classify(val: Value) -> Option<RpcMessage> {
    let Value::Object(mut map) = val else {
        return None;
    };
    let method = map
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);
    let id = map.remove("id").filter(|v| !v.is_null());
    let params = map.remove("params").unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(method)) => Some(RpcMessage::Request { id, method, params }),
        (None, Some(method)) => Some(RpcMessage::Notification { method, params }),
        (Some(id), None) => {
            if let Some(error) = map.remove("error") {
                Some(RpcMessage::Error { id, error })
            } else {
                map.remove("result")
                    .map(|result| RpcMessage::Response { id, result })
            }
        }
        (None, None) => None,
    }
}

fn id_matches(id: &Value, expected: i64) -> bool {
    id.as_i64() == Some(expected)
        || id.as_str().and_then(|s| s.trim().parse::<i64>().ok()) == Some(expected)
}

fn id_to_string(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn rpc_error_message(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| extract_any_text(error))
}

async fn write_json_line(stdin: &mut ChildStdin, msg: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_string(msg).map_err(std::io::Error::other)?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}

enum TurnEnd {
    Completed,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexErrorCategory {
    Limit,
    Service,
    AccessPolicy,
    ProductError,
    Transport,
    Unknown,
}

impl CodexErrorCategory {
    fn is_retryable(self) -> bool {
        matches!(self, Self::Service | Self::Transport | Self::Unknown)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Limit => "limit",
            Self::Service => "service",
            Self::AccessPolicy => "access_policy",
            Self::ProductError => "product_error",
            Self::Transport => "transport",
            Self::Unknown => "unknown",
        }
    }

    // Only known wire variants can supply fields in the queue's retry tag.
    fn classify(info: &Value) -> (Self, &str, Option<i64>) {
        if let Some(code) = info.as_str() {
            let category = match code {
                "contextWindowExceeded" | "sessionBudgetExceeded" | "usageLimitExceeded" => {
                    Self::Limit
                }
                "serverOverloaded" | "internalServerError" => Self::Service,
                "cyberPolicy" | "misalignmentPolicyViolation" | "unauthorized" | "sandboxError" => {
                    Self::AccessPolicy
                }
                "badRequest" | "threadRollbackFailed" | "other" => Self::ProductError,
                _ => return (Self::Unknown, "unknown", None),
            };
            return (category, code, None);
        }
        if let Some(fields) = info.as_object().filter(|fields| fields.len() == 1)
            && let Some((code, detail)) = fields.iter().next()
        {
            match code.as_str() {
                "httpConnectionFailed"
                | "responseStreamConnectionFailed"
                | "responseStreamDisconnected"
                | "responseTooManyFailedAttempts" => {
                    return (Self::Transport, code, detail["httpStatusCode"].as_i64());
                }
                "activeTurnNotSteerable" => return (Self::ProductError, code, None),
                _ => {}
            }
        }
        (Self::Unknown, "unknown", None)
    }
}

impl TurnEnd {
    fn failed(turn: &Value, status: &str, fallback: Option<&str>) -> Self {
        let error = &turn["error"];
        let message = str_field(error, "message")
            .or(fallback)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("codex turn {status}"));
        let (category, code, http_status) = CodexErrorCategory::classify(&error["codexErrorInfo"]);
        let http = http_status
            .map(|s| format!(" http_status={s}"))
            .unwrap_or_default();
        Self::Failed(format!(
            "{message} [codex_error category={} code={code} retryable={}{http}]",
            category.label(),
            category.is_retryable(),
        ))
    }
}

/// Runs one Flock dispatch turn over `codex app-server` stdio JSON-RPC.
pub async fn run_codex_app_server(
    req: CodexAppServerRequest<'_, impl Into<CodexPermissionMode> + Copy>,
) -> std::result::Result<CodexCliRunOutcome, CodexAppServerError> {
    let raw_args = build_app_server_args();
    let (program, spawn_args) = if is_windows_batch_file(req.codex_bin) {
        match unwrap_windows_cmd_shim(req.codex_bin, req.search_dirs, cfg!(windows)) {
            Some((prog, mut prefix)) => {
                prefix.extend(raw_args);
                (prog, prefix)
            }
            None => (req.codex_bin.to_path_buf(), raw_args),
        }
    } else {
        (req.codex_bin.to_path_buf(), raw_args)
    };

    let mut cmd = Command::new(&program);
    cmd.args(&spawn_args)
        .stdin(Stdio::piped())
        .env("FLOCK_WORKER_PEER", "chatgpt")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    scrub_flock_internal_env(cmd.as_std_mut());
    configure_isolated_process_group(cmd.as_std_mut());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    if let Some(dir) = req.mode.cwd() {
        let p = Path::new(dir);
        if p.is_dir() {
            cmd.current_dir(p);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        CodexAppServerError::Unsupported(format!(
            "failed to spawn `{} app-server`: {e}",
            program.display()
        ))
    })?;

    let group = ProcessGroupGuard::new(child.id());
    let mut stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        terminate_process_tree(&mut child, group, stdin, APP_SERVER_SHUTDOWN_GRACE).await;
        return Err(CodexAppServerError::Unsupported(
            "codex app-server stdout pipe unavailable".to_string(),
        ));
    };
    let stderr_task = spawn_bounded_stderr_drain(child.stderr.take());

    let mut mapper = AppServerEventMapper::new(
        req.peer_id,
        req.initial_session_id,
        req.room_id.clone(),
        req.message_id.clone(),
    );
    let mut thread_id: Option<String> = None;

    let drive = drive_session(&req, &mut stdin, stdout, &mut mapper, &mut thread_id).await;

    // Always reap the child so it never lingers as an orphan: after a finished turn close stdin
    // and allow a short grace period (lets Codex flush its rollout); on handshake failure,
    // timeout, or protocol error kill immediately (no reason to wait for a broken child).
    if drive.is_ok() {
        terminate_process_tree(&mut child, group, stdin, APP_SERVER_SHUTDOWN_GRACE).await;
    } else {
        drop(stdin);
        terminate_process_tree(&mut child, group, None, Duration::ZERO).await;
    }
    // stdout EOF can race the final stderr read. finish_stderr already bounds the wait.
    let stderr_text = crate::cli_stream::finish_stderr(stderr_task).await;

    let with_stderr = |msg: String| match first_non_empty_excerpt(&stderr_text) {
        Some(err) => format!("{msg} (stderr: {err})"),
        None => msg,
    };
    let is_resume = matches!(req.mode, CodexCliMode::Resume { .. });
    match drive {
        Ok(TurnEnd::Completed) => Ok(CodexCliRunOutcome {
            session_id: thread_id,
            reply_text: mapper.final_reply(),
            used_queue_fallback: false,
        }),
        Ok(TurnEnd::Failed(msg)) => Err(CodexAppServerError::Failed(msg)),
        Err(DriveError::HandshakeTimeout(msg)) => {
            Err(CodexAppServerError::HandshakeTimeout(with_stderr(format!(
                "{msg}. Under high load, retry or increase FLOCK_CODEX_HANDSHAKE_TIMEOUT_SECS."
            ))))
        }
        Err(DriveError::PreTurn(msg)) => {
            if is_resume && is_codex_active_writer_conflict(&stderr_text, &msg) {
                return Err(CodexAppServerError::ActiveWriterConflict(msg));
            }
            let detail = if msg.is_empty() {
                first_non_empty_excerpt(&stderr_text)
                    .unwrap_or_else(|| "app-server handshake failed".to_string())
            } else {
                with_stderr(msg)
            };
            Err(CodexAppServerError::Unsupported(detail))
        }
        Err(DriveError::MidTurn(msg)) => Err(CodexAppServerError::Failed(with_stderr(msg))),
    }
}

enum DriveError {
    /// Startup exceeded its budget before the server answered `initialize`.
    HandshakeTimeout(String),
    /// Before `turn/start` was accepted -> eligible for exec fallback.
    PreTurn(String),
    /// After the turn was accepted.
    MidTurn(String),
}

async fn drive_session(
    req: &CodexAppServerRequest<'_, impl Into<CodexPermissionMode> + Copy>,
    stdin: &mut Option<ChildStdin>,
    stdout: tokio::process::ChildStdout,
    mapper: &mut AppServerEventMapper,
    thread_id: &mut Option<String>,
) -> std::result::Result<TurnEnd, DriveError> {
    let permission_mode = req.skip_permissions.into();
    let started = Instant::now();
    let overall_cap = flock_core::cli_wall_cap(req.timeout);
    let overall_deadline = started + overall_cap;
    let mut idle_deadline = started + req.timeout;
    let handshake_budget = req.handshake_timeout.min(overall_cap);
    let handshake_deadline = started + handshake_budget;
    let mut phase = Phase::Initializing;
    let mut turn_id: Option<String> = None;
    let mut turn_started = false;
    let mut lines = BufReader::new(stdout).lines();

    let fail = |phase: Phase, msg: String| -> DriveError {
        // Once `turn/start` has been delivered the turn may already be running inside Codex, so
        // anything that goes wrong from then on must never trigger a duplicate exec turn.
        if phase < Phase::StartingTurn {
            DriveError::PreTurn(msg)
        } else {
            DriveError::MidTurn(msg)
        }
    };

    macro_rules! send {
        ($msg:expr) => {{
            let msg = $msg;
            let res = match stdin.as_mut() {
                Some(s) => {
                    let deadline = if phase == Phase::Initializing {
                        handshake_deadline
                    } else {
                        idle_deadline.min(overall_deadline)
                    };
                    match tokio::time::timeout_at(deadline, write_json_line(s, &msg)).await {
                        Ok(result) => result,
                        Err(_) if phase == Phase::Initializing => {
                            return Err(DriveError::HandshakeTimeout(
                                "Timed out writing to codex app-server during `initialize`".into(),
                            ));
                        }
                        Err(_) => {
                            return Err(fail(
                                phase,
                                "timed out writing codex app-server stdin".into(),
                            ));
                        }
                    }
                }
                None => Err(std::io::Error::other("stdin closed")),
            };
            if let Err(e) = res {
                return Err(fail(
                    phase,
                    format!("failed to write to codex app-server stdin: {e}"),
                ));
            }
        }};
    }

    let emit = |events: Vec<WsUiEvent>| {
        if let Some(tx) = req.ui_tx {
            for ev in events {
                let _ = tx.send(ev);
            }
        }
    };

    let discover = |sid: &str| {
        if let Some(cb) = req.on_session_discovered {
            cb(sid);
        }
    };

    send!(rpc_request(
        INITIALIZE_ID,
        "initialize",
        build_initialize_params()
    ));

    loop {
        let deadline = if phase == Phase::Initializing {
            handshake_deadline
        } else {
            idle_deadline.min(overall_deadline)
        };
        let line = match tokio::time::timeout_at(deadline, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                idle_deadline = Instant::now() + req.timeout;
                line
            }
            Ok(Ok(None)) => {
                return Err(fail(
                    phase,
                    if phase < Phase::StartingTurn {
                        String::new()
                    } else {
                        "codex app-server exited before the turn completed".to_string()
                    },
                ));
            }
            Ok(Err(e)) => {
                return Err(fail(
                    phase,
                    format!("codex app-server stdout read error: {e}"),
                ));
            }
            Err(_) => {
                return Err(if phase == Phase::Initializing {
                    DriveError::HandshakeTimeout(format!(
                        "No `initialize` response within {handshake_budget:?}"
                    ))
                } else if Instant::now() >= overall_deadline {
                    // Overall timeout is fatal regardless of phase (no duplicate exec turn).
                    DriveError::MidTurn(format!(
                        "codex app-server timed out after {}s overall",
                        overall_cap.as_secs()
                    ))
                } else {
                    DriveError::MidTurn(format!(
                        "codex app-server timed out after {}s without output",
                        req.timeout.as_secs()
                    ))
                });
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(classify);
        let Some(msg) = parsed else {
            if phase == Phase::Initializing {
                let excerpt: String = trimmed.chars().take(200).collect();
                return Err(DriveError::PreTurn(format!(
                    "binary does not speak the app-server JSON-RPC protocol (got: {excerpt})"
                )));
            }
            tracing::debug!(line = %trimmed, "ignoring non-JSON-RPC codex app-server output");
            continue;
        };

        match msg {
            RpcMessage::Request { id, method, params } => {
                let request_id = id_to_string(&id);
                let ctx = ElicitationRequestContext::new(
                    req.peer_id,
                    mapper.session_id(),
                    req.room_id.clone(),
                    req.message_id.clone(),
                )
                .with_request_id(request_id.clone());
                let reply = resolve_server_request_interactive(
                    &id,
                    &method,
                    &params,
                    &ctx,
                    req.elicitation_handler,
                    permission_mode == CodexPermissionMode::DangerouslyBypass,
                    req.interactive_approval,
                )
                .await;
                idle_deadline = Instant::now() + req.timeout;
                tracing::info!(
                    peer = %req.peer_id,
                    method = %method,
                    request_id = %request_id,
                    "answered codex app-server server->client request"
                );
                send!(reply.response);
                emit(reply.events);
            }
            RpcMessage::Notification { method, params } => {
                let notif_thread = str_field(&params, "threadId").map(str::to_string);
                let foreign_thread = matches!(
                    (&notif_thread, thread_id.as_deref()),
                    (Some(n), Some(t)) if n != t
                );

                if method == "thread/started"
                    && phase == Phase::OpeningThread
                    && thread_id.is_none()
                {
                    if let Some(tid) = params
                        .get("thread")
                        .and_then(|t| str_field(t, "id"))
                        .map(str::to_string)
                    {
                        mapper.set_session_id(tid.clone());
                        discover(&tid);
                        *thread_id = Some(tid);
                    }
                    continue;
                }

                if foreign_thread
                    || matches!((turn_id.as_deref(), str_field(&params, "turnId")),
                    (Some(current), Some(incoming)) if current != incoming)
                {
                    continue;
                }

                if phase >= Phase::StartingTurn
                    && (method == "turn/started" || method.starts_with("item/"))
                {
                    turn_started = true;
                }
                if method == "turn/completed" && phase >= Phase::StartingTurn {
                    let turn = params.get("turn").cloned().unwrap_or(Value::Null);
                    let completed_id = str_field(&turn, "id");
                    if let (Some(mine), Some(theirs)) = (turn_id.as_deref(), completed_id)
                        && mine != theirs
                    {
                        continue;
                    }
                    let Some(status) = str_field(&turn, "status") else {
                        continue;
                    };
                    return Ok(match status {
                        "completed" => TurnEnd::Completed,
                        other => TurnEnd::failed(&turn, other, mapper.error_message()),
                    });
                }

                let deltas = mapper.handle_notification(&method, &params);
                emit(deltas.into_iter().map(WsUiEvent::StreamDelta).collect());
            }
            RpcMessage::Response { id, result } => {
                if id_matches(&id, INITIALIZE_ID) && phase == Phase::Initializing {
                    phase = Phase::OpeningThread;
                    if let Some(cb) = req.on_handshake_complete {
                        cb();
                    }
                    send!(rpc_notification("initialized"));
                    let (method, params) = build_thread_request_with_permission_mode(
                        req.mode,
                        permission_mode,
                        req.model,
                    );
                    send!(rpc_request(THREAD_ID, method, params));
                } else if id_matches(&id, THREAD_ID) && phase == Phase::OpeningThread {
                    let tid = result
                        .get("thread")
                        .and_then(|t| str_field(t, "id"))
                        .or_else(|| str_field(&result, "threadId"))
                        .map(str::to_string)
                        .or_else(|| thread_id.clone());
                    let Some(tid) = tid else {
                        return Err(DriveError::PreTurn(
                            "thread response is missing `thread.id`".to_string(),
                        ));
                    };
                    if thread_id.as_deref() != Some(tid.as_str()) {
                        mapper.set_session_id(tid.clone());
                        discover(&tid);
                        *thread_id = Some(tid.clone());
                    }
                    phase = Phase::StartingTurn;
                    send!(rpc_request(
                        TURN_ID,
                        "turn/start",
                        build_turn_start_params(&tid, req.prompt)
                    ));
                } else if id_matches(&id, TURN_ID) && phase == Phase::StartingTurn {
                    let turn = result.get("turn").cloned().unwrap_or(Value::Null);
                    turn_id = str_field(&turn, "id").map(str::to_string);
                    turn_started = true;
                    phase = Phase::Running;
                    match str_field(&turn, "status") {
                        Some("completed") => return Ok(TurnEnd::Completed),
                        Some(status @ ("failed" | "interrupted")) => {
                            return Ok(TurnEnd::failed(&turn, status, mapper.error_message()));
                        }
                        _ => {}
                    }
                }
            }
            RpcMessage::Error { id, error } => {
                let msg = rpc_error_message(&error);
                if id_matches(&id, TURN_ID) && phase == Phase::StartingTurn {
                    if !turn_started && is_codex_active_writer_conflict("", &msg) {
                        return Err(DriveError::PreTurn(msg));
                    }
                    // Turn rejected: thread already exists, so never duplicate via exec fallback.
                    return Err(DriveError::MidTurn(format!("turn/start rejected: {msg}")));
                }
                if (phase == Phase::Initializing && id_matches(&id, INITIALIZE_ID))
                    || (phase == Phase::OpeningThread && id_matches(&id, THREAD_ID))
                {
                    return Err(DriveError::PreTurn(msg));
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    async fn run_script(
        body: &str,
        prompt: &str,
    ) -> Result<CodexCliRunOutcome, CodexAppServerError> {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
read -r init
echo '{{"id":1,"result":{{}}}}'
read -r initialized
read -r thread
echo '{{"id":2,"result":{{"thread":{{"id":"s"}}}}}}'
{body}
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        run_codex_app_server(CodexAppServerRequest {
            codex_bin: &script,
            search_dirs: &[],
            mode: &CodexCliMode::Resume {
                session_id: "s".into(),
                cwd: None,
            },
            prompt,
            peer_id: "p",
            initial_session_id: "s",
            room_id: None,
            message_id: None,
            ui_tx: None,
            on_handshake_complete: None,
            on_session_discovered: None,
            elicitation_handler: None,
            interactive_approval: None,
            timeout: Duration::from_secs(1),
            handshake_timeout: Duration::from_secs(6),
            skip_permissions: false,
            model: None,
        })
        .await
    }

    #[tokio::test]
    async fn blocked_turn_write_is_bounded_and_fatal() {
        let result = tokio::time::timeout(
            Duration::from_secs(4),
            run_script("exec sleep 6", &"x".repeat(1024 * 1024)),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(CodexAppServerError::Failed(msg)) if msg.contains("stdin")));
    }

    #[tokio::test]
    async fn failed_turns_report_retry_policy_on_response_and_notification() {
        for (body, expected) in [
            (
                r#"echo '{"id":3,"result":{"turn":{"status":"failed","error":{"message":"full","codexErrorInfo":"contextWindowExceeded"}}}}'"#,
                "full [codex_error category=limit code=contextWindowExceeded retryable=false]",
            ),
            (
                r#"echo '{"id":3,"result":{"turn":{"id":"t","status":"inProgress"}}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t","status":"failed","error":{"message":"lost","codexErrorInfo":{"responseStreamDisconnected":{"httpStatusCode":429}}}}}}'"#,
                "lost [codex_error category=transport code=responseStreamDisconnected retryable=true http_status=429]",
            ),
            (
                r#"echo '{"id":3,"result":{"turn":{"status":"failed"}}}'"#,
                "codex turn failed [codex_error category=unknown code=unknown retryable=true]",
            ),
        ] {
            let err = run_script(&format!("read -r turn\n{body}"), "hi")
                .await
                .unwrap_err();
            assert_eq!(err, CodexAppServerError::Failed(expected.into()));
            assert!(
                matches!(FlockError::from(err), FlockError::Internal(msg) if msg.ends_with(expected))
            );
        }
    }

    #[test]
    fn codex_error_variants_preserve_retry_policy() {
        use CodexErrorCategory::*;
        for (category, retryable, codes) in [
            (
                Limit,
                false,
                &[
                    "contextWindowExceeded",
                    "sessionBudgetExceeded",
                    "usageLimitExceeded",
                ][..],
            ),
            (Service, true, &["serverOverloaded", "internalServerError"]),
            (
                AccessPolicy,
                false,
                &[
                    "cyberPolicy",
                    "misalignmentPolicyViolation",
                    "unauthorized",
                    "sandboxError",
                ],
            ),
            (
                ProductError,
                false,
                &["badRequest", "threadRollbackFailed", "other"],
            ),
        ] {
            for &code in codes {
                let info = json!(code);
                assert_eq!(CodexErrorCategory::classify(&info), (category, code, None));
            }
            assert_eq!(category.is_retryable(), retryable);
        }
        for code in [
            "httpConnectionFailed",
            "responseStreamConnectionFailed",
            "responseStreamDisconnected",
            "responseTooManyFailedAttempts",
        ] {
            let info = json!({(code): {"httpStatusCode": 502}});
            assert_eq!(
                CodexErrorCategory::classify(&info),
                (Transport, code, Some(502))
            );
        }
        assert!(Transport.is_retryable());
        assert_eq!(
            CodexErrorCategory::classify(&json!({"activeTurnNotSteerable": {}})),
            (ProductError, "activeTurnNotSteerable", None)
        );
        assert_eq!(
            CodexErrorCategory::classify(
                &json!({"httpConnectionFailed": {"httpStatusCode": "429"}})
            ),
            (Transport, "httpConnectionFailed", None)
        );
        for info in [Value::Null, json!("futureCode"), json!({"futureCode": {}})] {
            assert_eq!(
                CodexErrorCategory::classify(&info),
                (Unknown, "unknown", None)
            );
        }
        assert!(Unknown.is_retryable());
    }

    #[tokio::test]
    async fn failure_after_start_is_never_a_writer_fallback() {
        let result = run_script(r#"read -r turn
echo '{"id":3,"result":{"turn":{"id":"t","status":"inProgress"}}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t","status":"failed","error":{"message":"thread-store conflict"}}}}'"#, "hi").await;
        assert!(matches!(result, Err(CodexAppServerError::Failed(_))));
    }

    #[tokio::test]
    async fn skips_malformed_and_foreign_turn_events() {
        let result = run_script(
            r#"read -r turn
echo '{"id":3,"result":{"turn":{"id":"t","status":"inProgress"}}}'
echo '{"method":"turn/completed","params":{}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t"}}}'
echo '{"method":"item/agentMessage/delta","params":{"turnId":"other","delta":"foreign"}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"other","status":"completed"}}}'
echo '{"method":"item/agentMessage/delta","params":{"turnId":"t","delta":"mine"}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t","status":"completed"}}}'"#,
            "hi",
        )
        .await
        .unwrap();
        assert_eq!(result.reply_text.as_deref(), Some("mine"));
    }

    #[test]
    fn permission_modes_apply_to_new_and_resumed_threads() {
        use flock_core::CodexPermissionMode::*;

        for mode in [
            CodexCliMode::New { cwd: None },
            CodexCliMode::Resume {
                session_id: "s".into(),
                cwd: None,
            },
        ] {
            let (method, base) = build_thread_request_with_model(&mode, false, Some("m"));
            for (permission, fields) in [
                (Default, json!({})),
                (Never, json!({"approvalPolicy":"never"})),
                (
                    ApproveForMe,
                    json!({
                        "approvalPolicy":"on-request", "approvalsReviewer":"auto_review",
                        "sandbox":"workspace-write"
                    }),
                ),
                (
                    DangerouslyBypass,
                    json!({
                        "approvalPolicy":"never", "sandbox":"danger-full-access"
                    }),
                ),
            ] {
                let mut expected = base.clone();
                expected
                    .as_object_mut()
                    .unwrap()
                    .extend(fields.as_object().unwrap().clone());
                assert_eq!(
                    build_thread_request_with_permission_mode(&mode, permission, Some("m")),
                    (method, expected)
                );
            }
        }
    }

    #[test]
    fn thread_request_model_override_preserves_default_and_sets_when_given() {
        for mode in [
            CodexCliMode::New { cwd: Some("/tmp".into()) },
            CodexCliMode::Resume {
                session_id: "s-1".into(),
                cwd: Some("/tmp".into()),
            },
        ] {
            let (m0, p0) = build_thread_request(&mode, false);
            let (m1, p1) = build_thread_request_with_model(&mode, false, None);
            assert_eq!(m0, m1);
            assert_eq!(p0, p1);
            assert!(p0.get("model").is_none());

            let (m2, p2) = build_thread_request_with_model(&mode, false, Some("my-model-1"));
            assert_eq!(m0, m2);
            assert_eq!(p2.get("model").and_then(Value::as_str), Some("my-model-1"));
        }
    }

    #[tokio::test]
    async fn interactive_approval_handles_all_four_rpcs_and_respects_policy() {
        let ctx = ElicitationRequestContext::new(
            "chatgpt",
            "sess-1",
            Some("room-1".into()),
            Some("msg-1".into()),
        )
        .with_request_id("rpc-42");

        let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_cb = |resp: Option<InteractiveApprovalResponse>| -> InteractiveApprovalCallback {
            let called = Arc::clone(&called);
            Arc::new(move |_req| {
                called.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let out = resp.clone();
                Box::pin(async move { out })
            })
        };

        // 1. Command approval -> Approve (session)
        let cb = make_cb(Some(InteractiveApprovalResponse {
            decision: RoomApprovalDecision::Approve,
            note: Some("ok".into()),
            scope: RoomApprovalScope::Session,
        }));
        let reply = resolve_server_request_interactive(
            &json!(1),
            "item/commandExecution/requestApproval",
            &json!({"command": "cargo test"}),
            &ctx,
            None,
            false,
            Some(&cb),
        )
        .await;
        assert_eq!(reply.response["result"]["decision"], "acceptForSession");
        assert!(reply
            .events
            .iter()
            .all(|e| !matches!(e, WsUiEvent::ApprovalBlocked(_))));

        // 2. File change approval -> Approve (once)
        let cb_once = make_cb(Some(InteractiveApprovalResponse {
            decision: RoomApprovalDecision::Approve,
            note: None,
            scope: RoomApprovalScope::Once,
        }));
        let reply = resolve_server_request_interactive(
            &json!(2),
            "item/fileChange/requestApproval",
            &json!({"reason": "edit lib.rs"}),
            &ctx,
            None,
            false,
            Some(&cb_once),
        )
        .await;
        assert_eq!(reply.response["result"]["decision"], "accept");

        // 3. Permissions approval -> Approve (session)
        let reply = resolve_server_request_interactive(
            &json!(3),
            "item/permissions/requestApproval",
            &json!({"permissions": {"network": true}}),
            &ctx,
            None,
            false,
            Some(&cb),
        )
        .await;
        assert_eq!(reply.response["result"]["scope"], "session");
        assert_eq!(reply.response["result"]["permissions"]["network"], true);

        // 4. Non-CUA elicitation under ApproveComputerUse -> prompts & honors Deny
        let cb_deny = make_cb(Some(InteractiveApprovalResponse {
            decision: RoomApprovalDecision::Deny,
            note: Some("nope".into()),
            scope: RoomApprovalScope::Once,
        }));
        let reply = resolve_server_request_interactive(
            &json!(4),
            METHOD_MCP_ELICITATION_REQUEST,
            &json!({"serverName": "custom_mcp", "message": "allow?"}),
            &ctx,
            Some(&DefaultElicitationHandler),
            false,
            Some(&cb_deny),
        )
        .await;
        assert_eq!(reply.response["result"]["action"], "decline");
        assert!(reply
            .events
            .iter()
            .any(|e| matches!(e, WsUiEvent::ApprovalBlocked(_))));

        // 5. Timeout (None) -> safe decline + ApprovalBlocked
        let cb_timeout = make_cb(None);
        let reply = resolve_server_request_interactive(
            &json!(5),
            "item/commandExecution/requestApproval",
            &json!({"command": "rm -rf /tmp/x"}),
            &ctx,
            None,
            false,
            Some(&cb_timeout),
        )
        .await;
        assert_eq!(reply.response["result"]["decision"], "decline");
        assert!(reply
            .events
            .iter()
            .any(|e| matches!(e, WsUiEvent::ApprovalBlocked(_))));

        let calls_before_auto = called.load(std::sync::atomic::Ordering::SeqCst);
        // 6. CUA elicitation auto-approved without prompting
        let reply = resolve_server_request_interactive(
            &json!(6),
            METHOD_MCP_ELICITATION_REQUEST,
            &json!({"serverName": "cua_repl", "_meta": {"connector_id": "computer-use"}}),
            &ctx,
            Some(&DefaultElicitationHandler),
            false,
            Some(&cb_deny),
        )
        .await;
        assert_eq!(reply.response["result"]["action"], "accept");
        // 7. DenyAll declines immediately without prompting
        let deny_handler = PolicyElicitationHandler::new(ElicitationPolicy::DenyAll);
        let reply = resolve_server_request_interactive(
            &json!(7),
            METHOD_MCP_ELICITATION_REQUEST,
            &json!({"serverName": "custom_mcp", "message": "allow?"}),
            &ctx,
            Some(&deny_handler),
            false,
            Some(&cb_once),
        )
        .await;
        assert_eq!(reply.response["result"]["action"], "decline");
        assert_eq!(
            called.load(std::sync::atomic::Ordering::SeqCst),
            calls_before_auto
        );
    }
}
