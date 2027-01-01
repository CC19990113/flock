use crate::auth::{AuthRole, SessionGraphCapability};
use crate::goal::CallerIdentity;
use crate::inbox::{
    DEFAULT_ANTIGRAVITY_WAIT_SECS, DEFAULT_PULL_INBOX_WAIT_SECS, MAX_WAIT_INBOX_SECS,
};
use crate::memory_v2::{
    self, ConsolidateRequest, MemoryError, MemoryVaultSnapshot, VaultNote, VaultUpsertRequest,
};
use crate::queue::{ChannelSendRequest, validate_and_enqueue_channel};
use crate::state::HubState;
use axum::http;
#[cfg(test)]
use flock_core::WorktreeMergeResult;
use flock_core::{
    Attachment, COMMAND_LOG_MAX_OUTPUT_BYTES, CommandLogEntry, CreateGoalRequest,
    CreateWorktreeRequest, GoalCallbackMode, GoalControlRequest, GoalStatus, GoalTaskInput,
    GoalTaskReportRequest, GoalTaskStatus, ModuleId, RoomApproval, RoomApprovalKind,
    RoomApprovalSource, RoomApprovalStatus, RunState, SendMessageRequest, SessionFilter,
    SessionRef, SessionStrategy, TargetRoute, WorktreeArtifactMode, WsUiEvent, now_unix_ms,
    now_unix_secs, truncate_utf8_bytes,
};
use flock_sessiongraph::{SessionGraphError, SessionGraphQuery, vault::McpContextNote};
#[cfg(test)]
use flock_store::FlockStore;
use rmcp::{
    ErrorData, RoleServer,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock, ErrorCode},
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
use std::sync::Arc;

const SESSIONGRAPH_OPERATIONS: [&str; 10] = [
    "search",
    "recall",
    "timeline",
    "session",
    "event",
    "trace",
    "touched",
    "workspaces",
    "status",
    "index",
];
const SESSIONGRAPH_SOURCES: [&str; 11] = [
    "dsh",
    "antigravity",
    "chatgpt",
    "claude",
    "grok",
    "codebuddy",
    "zcode",
    "qoder",
    "kimi",
    "pi",
    "flock_rooms",
];
const SESSIONGRAPH_KINDS: [&str; 6] = [
    "user",
    "assistant",
    "tool",
    "tool_result",
    "title",
    "session_link",
];
const MEMORY_ACTIONS: [&str; 9] = [
    "index",
    "timeline",
    "details",
    "evidence",
    "context",
    "vault_list",
    "vault_save",
    "vault_delete",
    "vault_consolidate",
];
const MEMORY_SCOPES: [&str; 4] = ["global", "workspace", "agent", "shared"];
const MEMORY_TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];
const MEMORY_CONTEXT_MAX_TOKENS: usize = memory_v2::CONTEXT_TOKEN_LIMIT;

struct ToolSubscription(tokio::task::JoinHandle<()>);

impl Drop for ToolSubscription {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
pub struct FlockMcpServer {
    state: Arc<HubState>,
    // One handler per HTTP session. Clones and repeated initialized messages
    // share a subscription, dropped with the last handler for this session.
    subscription: Arc<std::sync::OnceLock<ToolSubscription>>,
}

impl FlockMcpServer {
    pub fn new(state: Arc<HubState>) -> Self {
        Self {
            state,
            subscription: Default::default(),
        }
    }

    fn subscribe_tools(&self, peer: rmcp::service::Peer<RoleServer>) {
        self.subscription.get_or_init(|| {
            let mut changes = self.state.modules.tool_list_changes();
            ToolSubscription(tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    if peer.is_transport_closed() {
                        break;
                    }
                    if let Err(error) = peer.notify_tool_list_changed().await {
                        tracing::debug!(%error, "MCP tool list notification failed");
                    }
                }
            }))
        });
    }
}

/// Builds the local MCP session manager with idle-kill disabled so >=300s long-polls survive.
pub fn build_mcp_session_manager() -> LocalSessionManager {
    let mut session_manager = LocalSessionManager::default();
    // SSE keep-alive pings do not reset rmcp's idle_deadline; disable it so >=300s long-polls aren't silently killed.
    session_manager.session_config.keep_alive = None;
    session_manager
}

pub fn build_mcp_service(
    state: Arc<HubState>,
) -> StreamableHttpService<FlockMcpServer, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_json_response(false)
        .with_legacy_session_mode(true);
    let session_manager = build_mcp_session_manager();
    StreamableHttpService::new(
        move || Ok(FlockMcpServer::new(Arc::clone(&state))),
        Arc::new(session_manager),
        config,
    )
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn resolve_peer_token(state: &HubState, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if flock_core::normalize_peer_alias(trimmed).as_deref() == Some("human") {
        return "human".to_string();
    }
    state
        .store
        .resolve_peer(trimmed)
        .ok()
        .flatten()
        .map(|p| p.id)
        .unwrap_or_else(|| trimmed.to_string())
}

fn caller_peer_from_ctx(
    state: &HubState,
    ctx: &RequestContext<RoleServer>,
) -> Result<Option<String>, ErrorData> {
    let Some(parts) = ctx.extensions.get::<http::request::Parts>() else {
        return Ok(None);
    };
    if let Some(peer) = crate::routes::peer_from_headers(&parts.headers).map_err(map_flock_err)? {
        return Ok(Some(resolve_peer_token(state, peer)));
    }
    if let Some(query) = parts.uri.query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "peer"
            {
                let decoded = percent_decode_query_value(v);
                let trimmed = decoded.trim();
                if trimmed.is_empty() {
                    return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                        "empty peer query parameter".into(),
                    )));
                }
                return Ok(Some(resolve_peer_token(state, trimmed)));
            }
        }
    }
    Ok(None)
}

fn resolve_mcp_send_caller(
    state: &HubState,
    ctx: &RequestContext<RoleServer>,
    params_from_peer: Option<&str>,
    params_from_session: Option<&str>,
    params_room_id: Option<&str>,
) -> Result<String, ErrorData> {
    let role = auth_role_from_ctx(ctx);
    if role == AuthRole::Federation {
        return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
            "MCP flock_send does not allow federation callers".into(),
        )));
    }
    let transport_peer = caller_peer_from_ctx(state, ctx)?;
    let param_peer = params_from_peer
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| resolve_peer_token(state, raw));

    match role {
        AuthRole::Peer => {
            if transport_peer
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("human"))
                || param_peer
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case("human"))
            {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "peer credentials cannot claim human identity over /mcp".into(),
                )));
            }
            if let (Some(tp), Some(pp)) = (transport_peer.as_deref(), param_peer.as_deref())
                && tp != pp
            {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "from_peer must match x-flock-peer / ?peer=".into(),
                )));
            }
        }
        AuthRole::Admin => {
            if transport_peer
                .as_deref()
                .is_some_and(|p| !p.eq_ignore_ascii_case("human"))
                && param_peer
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case("human"))
            {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "non-human peer context cannot claim human identity in from_peer".into(),
                )));
            }
        }
        AuthRole::Federation => unreachable!(),
    }

    let resolved = match role {
        AuthRole::Peer => transport_peer.or(param_peer),
        AuthRole::Admin => param_peer.or(transport_peer),
        AuthRole::Federation => unreachable!(),
    }
    .or_else(|| {
        let sid = params_from_session
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let room_hint = params_room_id.map(str::trim).filter(|s| !s.is_empty());
        state
            .store
            .find_unique_peer_by_session(sid, room_hint)
            .ok()
            .flatten()
    });

    let peer = resolved.ok_or_else(|| {
        ErrorData::invalid_params(
            "missing peer identity: connect to /mcp?peer=<peer_id>, provide x-flock-peer header, or pass from_peer (MCP never defaults to human)",
            None,
        )
    })?;
    // Unlike the internal Goal worker, MCP callers supply their own identity.
    if crate::queue::is_goal_system_peer(&peer) {
        return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
            "MCP callers cannot claim the Goal system identity".into(),
        )));
    }
    Ok(peer)
}

fn auth_role_from_ctx(ctx: &RequestContext<RoleServer>) -> AuthRole {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<AuthRole>())
        .copied()
        .unwrap_or(AuthRole::Peer)
}

fn require_admin(role: AuthRole) -> Result<(), ErrorData> {
    if role == AuthRole::Admin {
        return Ok(());
    }
    Err(map_flock_err(flock_core::FlockError::PermissionDenied(
        "This vault operation requires admin privileges".into(),
    )))
}

fn mcp_gateway_caller(
    state: &HubState,
    ctx: &RequestContext<RoleServer>,
) -> Result<Option<String>, ErrorData> {
    let role = auth_role_from_ctx(ctx);
    if role == AuthRole::Federation {
        return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
            "MCP gateway does not allow federation callers".into(),
        )));
    }
    let peer_id = caller_peer_from_ctx(state, ctx)?;
    if role != AuthRole::Admin && peer_id.is_none() {
        return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
            "MCP peer identity is required for non-admin callers".into(),
        )));
    }
    Ok(peer_id)
}

fn goal_caller_from_mcp_ctx(
    state: &HubState,
    ctx: &RequestContext<RoleServer>,
) -> Result<CallerIdentity, ErrorData> {
    let role = auth_role_from_ctx(ctx);
    let Some(peer_raw) = caller_peer_from_ctx(state, ctx)? else {
        return Err(ErrorData::invalid_params(
            "missing peer identity: connect to /mcp?peer=<peer_id> or provide x-flock-peer header (MCP never defaults to human)",
            None,
        ));
    };
    if peer_raw.eq_ignore_ascii_case("human") {
        if role == AuthRole::Admin {
            return Ok(CallerIdentity::Human);
        }
        return Err(ErrorData::invalid_params(
            "peer credentials cannot claim human identity over /mcp",
            None,
        ));
    }
    Ok(CallerIdentity::Peer(peer_raw))
}

fn json_result(val: Value) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(&val)
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn map_flock_err(err: flock_core::FlockError) -> ErrorData {
    match err {
        flock_core::FlockError::InvalidRequest(msg) => {
            ErrorData::invalid_params(msg, Some(json!({ "code": "invalid_request" })))
        }
        flock_core::FlockError::PermissionDenied(msg) => {
            ErrorData::invalid_params(msg, Some(json!({ "code": "permission_denied" })))
        }
        flock_core::FlockError::NotFound(msg) => {
            ErrorData::invalid_params(msg, Some(json!({ "code": "not_found" })))
        }
        flock_core::FlockError::Conflict(msg) => ErrorData::new(
            ErrorCode(-32010),
            format!("conflict: {msg}"),
            Some(json!({ "code": "conflict", "http_status": 409 })),
        ),
        flock_core::FlockError::ModuleRequired {
            module,
            message,
            install_hint,
        } => ErrorData::new(
            ErrorCode(-32053),
            format!("{message} (install with: {install_hint})"),
            Some(json!({
                "code": "module_required",
                "module": module,
                "message": message,
                "install_hint": install_hint,
            })),
        ),
        other => {
            ErrorData::internal_error(other.to_string(), Some(json!({ "code": "internal_error" })))
        }
    }
}

fn map_sg_err(err: SessionGraphError) -> ErrorData {
    crate::error::SessionGraphFailure(err).into()
}

fn sg_invalid(message: impl Into<String>) -> ErrorData {
    map_sg_err(SessionGraphError::InvalidRequest(message.into()))
}

// A missing filter is valid. An explicit null must never broaden a forced index.
fn present_string<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

fn default_local_node() -> String {
    "local".to_string()
}

fn canonical_source(raw: &str) -> Option<&'static str> {
    let source = raw.trim().to_ascii_lowercase();
    let canonical = match source.as_str() {
        "codex" => "chatgpt",
        "cc" => "claude",
        "codebuddy_cn" => "codebuddy",
        "zc" => "zcode",
        "qodercli" => "qoder",
        "kimi-code" => "kimi",
        "pi-code" | "pi_code" | "pi-agent" | "pi_agent" | "pi-coding-agent" | "pi_coding_agent" => {
            "pi"
        }
        "agy" => "antigravity",
        value => value,
    };
    SESSIONGRAPH_SOURCES
        .iter()
        .copied()
        .find(|candidate| *candidate == canonical)
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    /// Target peer ID or configured alias (e.g. "dsh", "antigravity", "chatgpt", "claude" or alias "cc", "grok", "codebuddy_cn", "zcode" / "zc", "qoder" / "qodercli", "kimi" / "kimi-code", or "pi" / "pi-code" / "pi-agent" / "pi-coding-agent").
    pub peer_id: String,
    /// Optional workspace path substring filter.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Optional case-insensitive query across title, summary, session_id, and workspace_path.
    #[serde(default)]
    pub query: Option<String>,
    /// Optional run state filter ("idle", "busy", "waiting_approval", or "offline").
    #[serde(default)]
    pub run_state: Option<String>,
    /// Maximum sessions to return (default 25, max 200).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Pagination offset (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionGraphParams {
    /// Canonical operation. L1 uses search/recall, L2 uses timeline, L3 uses session, and L4 uses event/trace for bounded evidence. Omit to use search.
    #[serde(default, deserialize_with = "present_string")]
    #[schemars(with = "SessionGraphOperationSchema")]
    pub operation: Option<String>,
    /// Search returns hits. Use mode="cards" for the same L1 digest cards as recall.
    #[serde(default)]
    pub mode: Option<String>,
    /// Text for search (BM25), recall (BM25 + offline vector ranking), or a touched path filter.
    #[serde(default)]
    pub query: Option<String>,
    /// Session ID or prefix.
    #[serde(default, alias = "sessionId")]
    pub session_id: Option<String>,
    /// Center sequence number for L3 "session" windowing (returns ±`window_turns` turns around this seq).
    #[serde(default, alias = "aroundSeq")]
    pub around_seq: Option<i64>,
    /// Inclusive lower sequence bound for L3 "session" range reading.
    #[serde(default, alias = "startSeq")]
    pub start_seq: Option<i64>,
    /// Inclusive upper sequence bound for L3 "session" range reading.
    #[serde(default, alias = "endSeq")]
    pub end_seq: Option<i64>,
    /// Number of turns before/after `around_seq` for L3 "session" windowing (default 4, max 20).
    #[serde(default, alias = "windowTurns")]
    #[schemars(range(min = 0, max = 20))]
    pub window_turns: Option<usize>,
    /// Fold heavy tool call/result payloads into compact `[tool_folded]` placeholders in "session" output (default true; expand individual entries via operation="event" + seq).
    #[serde(default, alias = "foldTools")]
    pub fold_tools: Option<bool>,
    /// Session character budget (1..=200000). MCP rejects the engine's unlimited value 0.
    #[serde(default, alias = "maxChars")]
    #[schemars(range(min = 1, max = 200_000))]
    pub max_chars: Option<usize>,
    /// Workspace path filter.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Canonical source filter. Accepted aliases are codex→chatgpt, cc→claude, codebuddy_cn→codebuddy, zc→zcode, qodercli→qoder, kimi-code→kimi, pi-code/pi-agent/pi-coding-agent→pi, and agy→antigravity.
    #[serde(default, deserialize_with = "present_string")]
    #[schemars(with = "SessionGraphSourceSchema")]
    pub source: Option<String>,
    /// Inclusive lower timestamp bound in Unix ms. The legacy after alias is accepted.
    #[serde(default, alias = "after")]
    pub since: Option<i64>,
    /// Inclusive upper timestamp bound in Unix ms. The legacy before alias is accepted.
    #[serde(default, alias = "before")]
    pub until: Option<i64>,
    /// Entry kind filter. Allowed values are user, assistant, tool, tool_result, title, and session_link.
    #[serde(default)]
    #[schemars(with = "Option<Vec<SessionGraphKindSchema>>", length(min = 1))]
    pub kinds: Option<Vec<String>>,
    /// Maximum results (1..=200), defaults to 5 for recall, 20 for local search and 50 for unwindowed session.
    #[serde(default)]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<usize>,
    /// Zero-based pagination offset.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Deduplicate search hits by session.
    #[serde(default, alias = "dedupeBySession")]
    pub dedupe_by_session: Option<bool>,
    /// Event sequence number (required for "event", optional for "trace").
    #[serde(default)]
    #[schemars(range(min = 0))]
    pub seq: Option<i64>,
    /// Context entries before seq (for "event").
    #[serde(default, alias = "windowBefore")]
    #[schemars(range(min = 0, max = 20))]
    pub window_before: Option<usize>,
    /// Context entries after seq (for "event").
    #[serde(default, alias = "windowAfter")]
    #[schemars(range(min = 0, max = 20))]
    pub window_after: Option<usize>,
    /// Lineage depth (for "trace").
    #[serde(default)]
    #[schemars(range(min = 1, max = 64))]
    pub depth: Option<usize>,
    /// Maximum search snippet (UTF-16 units) or recall digest (characters), 1..=280.
    #[serde(default, alias = "maxSnippetChars")]
    #[schemars(range(min = 1, max = 280))]
    pub max_snippet_chars: Option<usize>,
    /// Force full index rebuild (for "index").
    #[serde(default)]
    pub force: Option<bool>,
    /// Filter recall results to chunks containing error signals (for "recall").
    #[serde(default, alias = "hasErrors")]
    pub has_errors: Option<bool>,
    /// Filter recall results to chunks/sessions touching this file path or basename (for "recall").
    #[serde(default)]
    pub file: Option<String>,
    /// Exclusive upper sequence bound for upward pagination in L3 "session" reads (typically previous `prevSeq`).
    #[serde(default, alias = "beforeSeq")]
    pub before_seq: Option<i64>,
    /// Federation node scope. The runtime fills an omitted or empty value with local. Explicit all enables cross-machine fan-out.
    #[serde(default)]
    #[schemars(default = "default_local_node")]
    pub node: Option<String>,
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum SessionGraphOperationSchema {
    Search,
    Recall,
    Timeline,
    Session,
    Event,
    Trace,
    Touched,
    Workspaces,
    Status,
    Index,
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum SessionGraphSourceSchema {
    Dsh,
    Antigravity,
    Chatgpt,
    Claude,
    Grok,
    Codebuddy,
    Zcode,
    Qoder,
    Kimi,
    Pi,
    FlockRooms,
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum SessionGraphKindSchema {
    User,
    Assistant,
    Tool,
    ToolResult,
    Title,
    SessionLink,
}

impl SessionGraphParams {
    fn normalize_and_validate(&mut self, role: AuthRole) -> Result<(), ErrorData> {
        let operation = self
            .operation
            .as_deref()
            .unwrap_or("search")
            .trim()
            .to_ascii_lowercase();
        if !SESSIONGRAPH_OPERATIONS.contains(&operation.as_str()) {
            return Err(sg_invalid(format!(
                "unknown sessiongraph operation '{operation}'"
            )));
        }
        SessionGraphCapability::for_query(&operation, self.mode.as_deref())
            .require(role)
            .map_err(map_flock_err)?;
        if let Some(source) = &self.source {
            let canonical = canonical_source(source)
                .ok_or_else(|| sg_invalid(format!("unknown sessiongraph source '{source}'")))?;
            self.source = Some(canonical.to_owned());
        }
        self.node = Some(
            self.node
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("local")
                .to_owned(),
        );
        validate_bounded("limit", self.limit, 1, 200)?;
        validate_bounded("depth", self.depth, 1, 64)?;
        validate_bounded("window_turns", self.window_turns, 0, 20)?;
        validate_bounded("window_before", self.window_before, 0, 20)?;
        validate_bounded("window_after", self.window_after, 0, 20)?;
        validate_bounded("max_chars", self.max_chars, 1, 200_000)?;
        validate_bounded("max_snippet_chars", self.max_snippet_chars, 1, 280)?;

        if let Some(kinds) = &self.kinds {
            if kinds.is_empty() {
                return Err(sg_invalid("kinds must contain at least one value"));
            }
            for kind in kinds {
                if !SESSIONGRAPH_KINDS.contains(&kind.as_str()) {
                    return Err(sg_invalid(format!("unknown sessiongraph kind '{kind}'")));
                }
            }
        }
        if matches!(operation.as_str(), "session" | "event" | "trace")
            && self
                .session_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(sg_invalid(format!(
                "operation '{operation}' requires session_id"
            )));
        }
        if operation == "event" && self.seq.is_none() {
            return Err(sg_invalid("operation 'event' requires seq"));
        }
        if self.seq.is_some_and(|seq| seq < 0) {
            return Err(sg_invalid("seq must be non-negative"));
        }
        if self
            .since
            .zip(self.until)
            .is_some_and(|(start, end)| start > end)
        {
            return Err(sg_invalid("since must not exceed until"));
        }
        self.operation = Some(operation);
        Ok(())
    }

    /// Converts MCP parameters into a [`SessionGraphQuery`], forwarding all v5/v6 recall and windowing fields.
    pub fn into_query(self) -> SessionGraphQuery {
        SessionGraphQuery {
            operation: self.operation,
            mode: self.mode,
            query: self.query,
            session_id: self.session_id,
            seq: self.seq,
            around_seq: self.around_seq,
            start_seq: self.start_seq,
            end_seq: self.end_seq,
            before_seq: self.before_seq,
            window_turns: self.window_turns,
            fold_tools: self.fold_tools,
            max_chars: self.max_chars,
            limit: self.limit,
            offset: self.offset,
            window_before: self.window_before,
            window_after: self.window_after,
            depth: self.depth,
            workspace: self.workspace,
            source: self.source,
            file: self.file,
            has_errors: self.has_errors,
            since: self.since,
            until: self.until,
            kinds: self.kinds,
            dedupe_by_session: self.dedupe_by_session,
            max_snippet_chars: self.max_snippet_chars,
            force: self.force,
        }
    }
}

fn validate_bounded(
    name: &str,
    value: Option<usize>,
    min: usize,
    max: usize,
) -> Result<(), ErrorData> {
    if let Some(value) = value
        && (value < min || value > max)
    {
        return Err(sg_invalid(format!("{name} must be in {min}..={max}")));
    }
    Ok(())
}

fn normalize_sessiongraph_response(
    value: &mut Value,
    operation: &str,
    offset: usize,
    max_snippet_chars: Option<usize>,
) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let key = match operation {
        "search" if object.contains_key("cards") => "cards",
        "search" => "hits",
        "recall" => "cards",
        "timeline" => "sessions",
        "touched" => "files",
        "workspaces" => "workspaces",
        _ => return,
    };
    let items = object
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let end = offset.saturating_add(items.len());
    let total = object.get("total").and_then(Value::as_u64);
    let upstream_truncated = object
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // Timeline uses a lookahead row instead of a total. Search can also signal
    // truncated when only the snippet was clipped, even on the very last page.
    let has_more = end > offset
        && object
            .get("hasMore")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| total.map_or(upstream_truncated, |n| (end as u64) < n));
    let clipped = key == "cards"
        && max_snippet_chars.is_some_and(|cap| {
            items.iter().any(|item| {
                item["digest"]
                    .as_str()
                    .is_some_and(|s| s.ends_with('…') || s.chars().count() >= cap)
            })
        });
    // A large total alone is not evidence of a cap (especially across nodes).
    let capped = object
        .get("candidateCapped")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            key == "cards"
                && (items
                    .iter()
                    .any(|item| item["matchSignals"]["bm25Rank"] == 200)
                    || (items.is_empty() && total.is_some_and(|n| n > end as u64)))
        });
    let truncated = upstream_truncated || has_more || clipped || capped;
    let mut hints = Vec::new();
    if let Some(hint) = object
        .get("hint")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        hints.push(hint);
    }
    if has_more {
        hints.push("Continue with offset=nextOffset.");
    }
    if clipped || (upstream_truncated && !has_more && matches!(key, "hits" | "cards")) {
        hints.push("Use session for bounded details and event for exact evidence.");
    }
    if capped {
        hints.push("Candidate limit reached. Narrow the query or time range.");
    }
    if object
        .get("remoteErrors")
        .and_then(Value::as_array)
        .is_some_and(|v| !v.is_empty())
    {
        hints.push("Partial results. Inspect remoteErrors.");
    }
    let hint = hints.join(" ");
    object.insert("hasMore".into(), json!(has_more));
    object.insert("nextOffset".into(), json!(has_more.then_some(end)));
    object.insert("truncated".into(), json!(truncated));
    object.insert("candidateCapped".into(), json!(capped));
    object.insert("hint".into(), json!(hint));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAction {
    Index,
    Timeline,
    Details,
    Evidence,
    Context,
    VaultList,
    VaultSave,
    VaultDelete,
    VaultConsolidate,
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum MemoryScopeSchema {
    Global,
    Workspace,
    Agent,
    Shared,
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum MemoryTypeSchema {
    User,
    Feedback,
    Project,
    Reference,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlockMemoryParams {
    /// L1 index, L2 timeline, L3 details, L4 evidence, context or a local Markdown Vault action.
    pub action: MemoryAction,
    /// Search terms or a case-insensitive note filter.
    pub query: Option<String>,
    /// Index mode: cards (default, compact recall), search (entry hits), vault (published notes) or combined (notes and separate local history for an exact workspace path).
    pub mode: Option<String>,
    /// Required for details and evidence. Use the sessionId returned by index.
    #[serde(alias = "sessionId")]
    pub session_id: Option<String>,
    /// Required for evidence. Also accepted as a details window anchor.
    #[schemars(range(min = 0))]
    pub seq: Option<i64>,
    #[serde(alias = "aroundSeq")]
    pub around_seq: Option<i64>,
    #[serde(alias = "startSeq")]
    pub start_seq: Option<i64>,
    #[serde(alias = "endSeq")]
    pub end_seq: Option<i64>,
    #[serde(alias = "beforeSeq")]
    pub before_seq: Option<i64>,
    #[serde(alias = "after")]
    pub since: Option<i64>,
    #[serde(alias = "before")]
    pub until: Option<i64>,
    #[serde(alias = "windowBefore")]
    #[schemars(range(min = 0, max = 20))]
    pub window_before: Option<usize>,
    #[serde(alias = "windowAfter")]
    #[schemars(range(min = 0, max = 20))]
    pub window_after: Option<usize>,
    #[serde(alias = "windowTurns")]
    #[schemars(range(min = 0, max = 20))]
    pub window_turns: Option<usize>,
    /// Details character budget (default 10000).
    #[serde(alias = "maxChars")]
    #[schemars(range(min = 1, max = 200_000))]
    pub max_chars: Option<usize>,
    #[serde(alias = "maxSnippetChars")]
    #[schemars(range(min = 1, max = 280))]
    pub max_snippet_chars: Option<usize>,
    /// Fold heavy tools by default. Request evidence for the full event.
    #[serde(alias = "foldTools")]
    pub fold_tools: Option<bool>,
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// SessionGraph path filter or a single directory name for a workspace note.
    pub workspace: Option<String>,
    /// SessionGraph source, including the same runtime aliases as flock_sessiongraph.
    #[serde(default, deserialize_with = "present_string")]
    #[schemars(with = "SessionGraphSourceSchema")]
    pub source: Option<String>,
    /// Retrieval defaults to local. Set all for federation. The vault is local.
    #[serde(default)]
    #[schemars(default = "default_local_node")]
    pub node: Option<String>,
    /// Save and delete default to global. Workspace and agent scopes require their respective name.
    #[schemars(with = "Option<MemoryScopeSchema>")]
    pub scope: Option<String>,
    /// Required for vault_save.
    #[serde(rename = "type", alias = "kind")]
    #[schemars(with = "Option<MemoryTypeSchema>")]
    pub kind: Option<String>,
    pub agent: Option<String>,
    /// Note identifier within the scope. Generated on save if omitted, required for delete.
    pub id: Option<String>,
    pub title: Option<String>,
    /// Markdown body, required for vault_save.
    #[serde(alias = "body")]
    pub content: Option<String>,
    pub tags: Option<Vec<String>>,
    #[serde(alias = "isDraft", alias = "is_draft")]
    pub draft: Option<bool>,
    /// If-Match precondition. Supply the vault etag or the target note etag.
    #[serde(
        default,
        deserialize_with = "present_string",
        alias = "ifMatch",
        alias = "If-Match"
    )]
    pub if_match: Option<String>,
    /// Age threshold in days. Overrides individual note thresholds for this read.
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
    #[serde(alias = "staleOnly")]
    pub stale_only: Option<bool>,
    /// Preview consolidation without modifying any files. Omit or set false to apply changes.
    #[serde(alias = "dryRun")]
    pub dry_run: Option<bool>,
    /// Also remove stale drafts during consolidation.
    #[serde(
        alias = "pruneStale",
        alias = "prune_stale_drafts",
        alias = "pruneStaleDrafts"
    )]
    pub prune_stale: Option<bool>,
    /// Context budget including pretty JSON overhead (2..=1000, one UTF-8 byte per token).
    /// Very small budgets may omit metadata. The smallest object is two bytes.
    #[serde(alias = "maxTokens")]
    #[schemars(range(min = 2, max = 1_000))]
    pub max_tokens: Option<usize>,
    /// For context, also match workspace task labels (install dependencies, package manager,
    /// database, reply language) and prioritize workspace decisions and feedback under pressure.
    pub adaptive: Option<bool>,
}

impl FlockMemoryParams {
    fn graph_params(&self) -> Result<Option<SessionGraphParams>, ErrorData> {
        if self.adaptive.is_some() && self.action != MemoryAction::Context {
            return Err(sg_invalid("adaptive is only supported for context"));
        }
        let operation = match self.action {
            MemoryAction::Index => match self.mode.as_deref().unwrap_or("cards") {
                "search" => "search",
                "cards" => "recall",
                "vault" | "combined" => return Ok(None),
                _ => {
                    return Err(sg_invalid(
                        "index mode must be search, cards, vault or combined",
                    ));
                }
            },
            MemoryAction::Timeline => "timeline",
            MemoryAction::Details => "session",
            MemoryAction::Evidence => "event",
            _ => return Ok(None),
        };
        let mut params = SessionGraphParams {
            operation: Some(operation.to_owned()),
            query: self.query.clone(),
            session_id: self.session_id.clone(),
            workspace: self.workspace.clone(),
            source: self.source.clone(),
            node: self.node.clone(),
            since: self.since,
            until: self.until,
            limit: self.limit,
            offset: self.offset,
            seq: self.seq,
            around_seq: self.around_seq,
            start_seq: self.start_seq,
            end_seq: self.end_seq,
            before_seq: self.before_seq,
            window_turns: self.window_turns,
            window_before: self.window_before,
            window_after: self.window_after,
            max_snippet_chars: self.max_snippet_chars,
            max_chars: self.max_chars,
            fold_tools: self.fold_tools,
            ..Default::default()
        };
        if self.action == MemoryAction::Details {
            params.around_seq = self.around_seq.or(self.seq);
            params.fold_tools.get_or_insert(true);
            params.max_chars.get_or_insert(10_000);
        }
        Ok(Some(params))
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpAttachment {
    pub name: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpTargetRoute {
    /// Target peer ID or configured alias (e.g. "dsh", "antigravity", "chatgpt", "claude" or alias "cc", "grok", "codebuddy_cn", "zcode" / "zc", "qoder" / "qodercli", "kimi" / "kimi-code", "pi" / "pi-code" / "pi-agent" / "pi-coding-agent", or "human" when replying directly to a human-initiated room message).
    pub peer_id: String,
    /// Session routing strategy. For a new code or repository task, pass {"kind":"new","cwd":"/abs/path"} or an explicit {"kind":"existing","session_id":"..."}. For a reply to an existing room message via `reply_to`, omit this field to use automatic reply affinity, or pass {"kind":"existing","session_id":"<sender_session_id>"}. Never pass {"kind":"new"} when replying.
    #[serde(default)]
    pub session_strategy: Option<Value>,
    /// Optional per-invocation model override passed to the harness CLI/RPC without modifying any local config files. Omit (or pass empty string) to keep the harness default. Supported: chatgpt, claude, pi, kimi, qoder, codebuddy_cn, grok, antigravity (CLI mode). Rejected on dsh_desktop, zcode, and antigravity app_only.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SendParams {
    /// Optional calling peer ID (defaults to ?peer= query, x-flock-peer header, or unique from_session owner; never defaults to human).
    #[serde(default)]
    pub from_peer: Option<String>,
    /// Optional calling session/conversation ID for reply routing.
    #[serde(default)]
    pub from_session: Option<String>,
    /// Optional room ID to continue an existing conversation thread.
    #[serde(default)]
    pub room_id: Option<String>,
    /// Existing channel in this room. Defaults to main; replies inherit their parent's channel.
    #[serde(default)]
    pub channel_id: Option<String>,
    /// Explicit participant set (peer IDs/aliases, excluding human). Selects or creates a room-readable channel; targets only control whom to wake.
    #[serde(default)]
    pub channel_peers: Option<Vec<String>>,
    /// Concise descriptive conversation title chosen by the AI (e.g. "Fix Flock topbar zoom"). Provide when starting a new room or naming a room with a placeholder title.
    #[serde(default)]
    pub room_title: Option<String>,
    /// Destination peer routes.
    pub targets: Vec<McpTargetRoute>,
    /// Message text to deliver.
    pub content: String,
    /// Optional message ID being replied to.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// Optional structured attachments.
    #[serde(default)]
    pub attachments: Option<Vec<McpAttachment>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RoomHistoryParams {
    /// Room ID to inspect.
    pub room_id: String,
    /// Optional channel filter. Omit for all room-visible messages across channels.
    #[serde(default)]
    pub channel_id: Option<String>,
    /// Maximum number of recent messages to return (default 50).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoomSummaryOperation {
    Get,
    Set,
    Clear,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RoomSummaryParams {
    pub operation: RoomSummaryOperation,
    pub room_id: String,
    #[serde(flatten)]
    pub fields: crate::routes::RoomSummaryRequest,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReportStatusParams {
    /// Peer ID reporting status (e.g. "antigravity", "dsh", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder", "kimi", "pi").
    pub peer_id: String,
    /// Session or conversation ID.
    pub session_id: String,
    /// Current run state: "idle", "busy", "waiting_approval", or "offline".
    pub run_state: String,
    /// Optional human-readable session title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional workspace path.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Optional short status summary.
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitInboxParams {
    /// Optional Antigravity conversation/session ID to listen on (Antigravity native background wakeup; also receives Goal attention wakeups for Goals created by this session).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional Flock room ID to long-poll for new replies from other peers (supported for all peers: Antigravity, DSH, Codex, Claude, Grok, CodeBuddy CN, ZCode, Qoder, Kimi Code, and Pi).
    #[serde(default)]
    pub room_id: Option<String>,
    /// Room channel to wait on (defaults to main). The anchor must be in this channel.
    #[serde(default)]
    pub channel_id: Option<String>,
    /// Optional Goal ID to long-poll for Goal progress, task completions, attention/approval requests, or terminal completion across all peers.
    #[serde(default)]
    pub goal_id: Option<String>,
    /// Optional message ID anchor (typically `message_id` from `flock_send` or `wait_cursor` from `flock_goal(create)`) so fast replies arriving before `flock_wait_inbox` starts are never missed.
    #[serde(default)]
    pub after_message_id: Option<String>,
    /// Optional caller peer ID (defaults to `?peer=` query or `x-flock-peer` header). Used to exclude self-messages in room/goal waits or listen on a peer's pull-inbox.
    #[serde(default)]
    pub peer_id: Option<String>,
    /// Maximum seconds to wait (1–1800). Native session waits default to 300. Room and goal waits default to 300 for Antigravity and 55 for other callers. Pull-inbox waits default to 55.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpListParams {
    /// Optional managed MCP server ID to filter or inspect.
    #[serde(default)]
    pub server: Option<String>,
    /// Optional keyword filter matched against server id, tool name, and description.
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpSchemaParams {
    /// Managed MCP server ID (from flock_mcp_list).
    pub server: String,
    /// Tool name on that MCP server.
    pub tool: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct McpCallParams {
    /// Managed MCP server ID (from flock_mcp_list).
    pub server: String,
    /// Tool name to invoke on that MCP server.
    pub tool: String,
    /// Optional JSON object arguments matching the tool's inputSchema.
    #[serde(default)]
    pub arguments: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalOperationParam {
    Create,
    Get,
    List,
    Report,
    Control,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalControlActionParam {
    Approve,
    SkipVerify,
    Answer,
    Retry,
    Pause,
    Resume,
    Cancel,
    RenewLease,
}

impl GoalControlActionParam {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::SkipVerify => "skip_verify",
            Self::Answer => "answer",
            Self::Retry => "retry",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Cancel => "cancel",
            Self::RenewLease => "renew_lease",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalReportStatusParam {
    Continue,
    Done,
    NeedsInput,
    Failed,
}

impl GoalReportStatusParam {
    fn into_task_status(self) -> GoalTaskStatus {
        match self {
            Self::Continue => GoalTaskStatus::Continue,
            Self::Done => GoalTaskStatus::Done,
            Self::NeedsInput => GoalTaskStatus::NeedsInput,
            Self::Failed => GoalTaskStatus::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalCallbackModeParam {
    Notify,
    Inject,
}

impl GoalCallbackModeParam {
    fn into_mode(self) -> GoalCallbackMode {
        match self {
            Self::Notify => GoalCallbackMode::Notify,
            Self::Inject => GoalCallbackMode::Inject,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatusFilterParam {
    PendingApproval,
    Active,
    Paused,
    NeedsAttention,
    Completed,
    Failed,
    Cancelled,
}

impl GoalStatusFilterParam {
    fn into_status(self) -> GoalStatus {
        match self {
            Self::PendingApproval => GoalStatus::PendingApproval,
            Self::Active => GoalStatus::Active,
            Self::Paused => GoalStatus::Paused,
            Self::NeedsAttention => GoalStatus::NeedsAttention,
            Self::Completed => GoalStatus::Completed,
            Self::Failed => GoalStatus::Failed,
            Self::Cancelled => GoalStatus::Cancelled,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectionRefParam {
    pub projection_id: String,
    pub base_revision: String,
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct GoalLoopSlotSchema {
    peer: String,
    role: Option<String>,
    model: Option<String>,
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct GoalLoopSchema {
    enabled: bool,
    max_rounds: Option<u32>,
    max_duration_secs: Option<u64>,
    max_stagnant_rounds: Option<u32>,
    max_handoff_chars: Option<usize>,
    fresh_session: Option<bool>,
    stop_file: Option<String>,
    rotation: Option<Vec<GoalLoopSlotSchema>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalTaskInputParam {
    /// Optional bounded loop. Peer requests require human approval.
    #[serde(default, rename = "loop")]
    #[schemars(with = "Option<GoalLoopSchema>")]
    pub loop_config: Option<flock_core::GoalLoopConfig>,
    /// Short unique key within the goal (e.g. "db", "api", "ui"), used in blocked_by.
    pub key: String,
    /// Optional concise task title (defaults to `key` if omitted or empty).
    #[serde(default)]
    pub title: Option<String>,
    /// Detailed execution instruction for the assigned peer.
    pub instruction: String,
    /// Target peer ID or alias (e.g. "claude", "cc", "chatgpt", "dsh", "antigravity", "grok", "codebuddy_cn", "zcode", "qoder", "kimi", "pi").
    pub assignee_peer: String,
    /// Optional keys of upstream tasks in this goal that must finish (`done`) before dispatching this task.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Optional workspace path override for this task (essential when assigning tasks to remote machines with different OS paths).
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Optional workspace projection handle `{ projection_id, base_revision }` so remote workers execute inside an isolated synced sandbox.
    #[serde(default)]
    pub projection: Option<ProjectionRefParam>,
    /// Optional resource lock key (defaults to workspace-wide exclusive lock; use distinct keys for parallel tasks, or "global:<name>" for cross-workspace locks).
    #[serde(default)]
    pub lock_key: Option<String>,
    /// Optional shell verification command run in workspace_path (goals submitted by peers with verify_cmd start in `pending_approval` until approved by human).
    #[serde(default)]
    pub verify_cmd: Option<String>,
    /// Optional per-invocation model override passed to the assigned harness CLI/RPC without modifying any local config files. Omit to keep the harness default. Supported: chatgpt, claude, pi, kimi, qoder, codebuddy_cn, grok, antigravity (CLI mode). Rejected on dsh_desktop, zcode, and antigravity app_only.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalParams {
    /// Operation: "create", "get" (or "list"; omit goal_id/room_id to list), "report" (worker only), or "control" (origin/human/worker renew_lease).
    pub operation: GoalOperationParam,
    /// Goal title (required for "create").
    #[serde(default)]
    pub title: Option<String>,
    /// Goal description (required for "create").
    #[serde(default)]
    pub description: Option<String>,
    /// Optional overall acceptance criteria (for "create").
    #[serde(default)]
    pub acceptance: Option<String>,
    /// Absolute workspace directory path (required for "create").
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Optional calling session/conversation ID (recorded as origin_session on "create" or worker session on "report").
    #[serde(default)]
    pub from_session: Option<String>,
    /// Optional callback mode ("notify" default, or "inject" for Idle push_gui origins; push_cli origins always use "notify").
    #[serde(default)]
    pub callback_mode: Option<GoalCallbackModeParam>,
    /// Optional per-task lease timeout in seconds (default 900; nested child goals inherit parent's timeout when omitted).
    #[serde(default)]
    pub lease_timeout_secs: Option<u64>,
    /// Optional parent goal ID when creating a nested child goal.
    #[serde(default)]
    pub parent_goal_id: Option<String>,
    /// Optional parent task ID when a running worker creates a nested child goal (automatically resolves parent_goal_id and guards against workspace lock deadlocks).
    #[serde(default)]
    pub parent_task_id: Option<String>,
    /// Inline DAG tasks (required for "create").
    #[serde(default)]
    pub tasks: Option<Vec<GoalTaskInputParam>>,
    /// Goal ID (for "get" or "control", optional ownership check for "report").
    #[serde(default)]
    pub goal_id: Option<String>,
    /// Room ID filter (for "get").
    #[serde(default)]
    pub room_id: Option<String>,
    /// When true on "get" with goal_id/room_id, omits full task instructions and recent_events to minimize context size.
    #[serde(default)]
    pub compact: Option<bool>,
    /// Optional status filter when listing goals in "get".
    #[serde(default)]
    pub status_filter: Option<GoalStatusFilterParam>,
    /// Control action (for "control"): "approve", "skip_verify", "answer", "retry", "pause", "resume", "cancel", or "renew_lease".
    #[serde(default)]
    pub action: Option<GoalControlActionParam>,
    /// Answer text (for "answer"), approval note (for "approve"), cancellation reason (for "cancel"), or extension seconds (for "renew_lease").
    #[serde(default)]
    pub text: Option<String>,
    /// Task ID (required for "report", control "answer"/"retry"/"renew_lease", and task-level "approve").
    #[serde(default)]
    pub task_id: Option<String>,
    /// Next-round context, required for continue. End the turn immediately after reporting.
    #[serde(default)]
    pub handoff: Option<String>,
    /// Worker report status (for "report"): "done", "continue", "needs_input", or "failed".
    #[serde(default)]
    pub status: Option<GoalReportStatusParam>,
    /// Concise delivery summary (for "report").
    #[serde(default)]
    pub summary: Option<String>,
    /// Clarification question (for "report" with status="needs_input").
    #[serde(default)]
    pub question: Option<String>,
}

fn validate_memory_params(params: &FlockMemoryParams) -> Result<(), ErrorData> {
    validate_bounded("limit", params.limit, 1, 200)?;
    validate_bounded(
        "max_tokens",
        params.max_tokens,
        2,
        MEMORY_CONTEXT_MAX_TOKENS,
    )?;
    if params.action == MemoryAction::Index
        && matches!(params.mode.as_deref(), Some("vault" | "combined"))
        && (params.query.as_deref().is_none_or(|q| q.trim().is_empty())
            || params.id.is_some()
            || params.stale_only.is_some()
            || params.staleness_days.is_some()
            || params.node.as_deref().is_some_and(|n| n != "local")
            || params.session_id.is_some()
            || params.source.is_some()
            || params.offset.is_some()
            || params.since.is_some()
            || params.until.is_some()
            || params.scope.is_some()
            || params.kind.is_some())
    {
        return Err(sg_invalid(
            "vault search is local and accepts query, workspace, agent and limit",
        ));
    }
    let scope = params.scope.as_deref().unwrap_or("global");
    if !MEMORY_SCOPES.contains(&scope) {
        return Err(sg_invalid(
            "scope must be global, workspace, agent, or shared",
        ));
    }
    if params
        .kind
        .as_deref()
        .is_some_and(|kind| !MEMORY_TYPES.contains(&kind))
    {
        return Err(sg_invalid(
            "type must be user, feedback, project, or reference",
        ));
    }
    for (name, value) in [
        ("id", params.id.as_deref()),
        ("workspace", params.workspace.as_deref()),
        ("agent", params.agent.as_deref()),
    ] {
        if let Some(value) = value {
            if name == "workspace" && flock_sessiongraph::vault::project_id(value).is_some() {
                continue;
            }
            memory_v2::component(value, name).map_err(map_memory_error)?;
        }
    }
    if params.dry_run == Some(true) && params.action != MemoryAction::VaultConsolidate {
        return Err(sg_invalid(
            "dry_run is only supported for vault_consolidate",
        ));
    }
    if matches!(
        params.action,
        MemoryAction::VaultSave | MemoryAction::VaultDelete
    ) {
        if (scope == "workspace") != params.workspace.is_some()
            || (scope == "agent") != params.agent.is_some()
        {
            return Err(sg_invalid(
                "provide workspace only for workspace scope and agent only for agent scope",
            ));
        }
        if params.action == MemoryAction::VaultDelete && params.id.is_none() {
            return Err(sg_invalid("vault_delete requires id"));
        }
        if params.action == MemoryAction::VaultSave
            && (params.kind.is_none()
                || params
                    .content
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty()))
        {
            return Err(sg_invalid("vault_save requires type and non-empty content"));
        }
    }
    Ok(())
}

fn map_memory_error(error: MemoryError) -> ErrorData {
    let (code, name, category) = match error.status.as_u16() {
        400 | 422 => return sg_invalid(error.message),
        404 => (-32004, "MEMORY_NOT_FOUND", "not_found"),
        412 => (-32010, "MEMORY_ETAG_MISMATCH", "conflict"),
        409 => (-32010, "MEMORY_CONFLICT", "conflict"),
        413 => (-32013, "MEMORY_INDEX_LIMIT", "limit"),
        _ => return ErrorData::internal_error(error.message, None),
    };
    ErrorData::new(
        ErrorCode(code),
        error.message,
        Some(json!({
            "code": name, "category": category, "http_status": error.status.as_u16(), "retryable": false
        })),
    )
}

fn build_vault_list_query(params: &FlockMemoryParams) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    if params.action == MemoryAction::Index && params.mode.as_deref() == Some("combined") {
        ser.append_pair("history", "true");
    }
    if params.adaptive == Some(true) {
        ser.append_pair("adaptive", "true");
        if let Some(budget) = params.max_tokens {
            ser.append_pair("max_tokens", &budget.to_string());
        }
    }
    if let Some(v) = &params.id {
        ser.append_pair("id", v);
    }
    if let Some(v) = params.offset {
        ser.append_pair("offset", &v.to_string());
    }
    if let Some(v) = &params.scope {
        ser.append_pair("scope", v);
    }
    if let Some(v) = &params.kind {
        ser.append_pair("type", v);
    }
    if let Some(v) = &params.workspace {
        ser.append_pair("workspace", v);
    }
    if let Some(v) = &params.agent {
        ser.append_pair("agent", v);
    }
    if let Some(v) = &params.query {
        ser.append_pair("query", v);
    }
    if params.stale_only == Some(true) {
        ser.append_pair("stale_only", "true");
    }
    if let Some(v) = params.staleness_days {
        ser.append_pair("staleness_days", &v.to_string());
    }
    if let Some(v) = params.limit {
        ser.append_pair("limit", &v.to_string());
    }
    ser.finish()
}

fn encode_path_segment(raw: &str) -> String {
    let mut url = url::Url::parse("http://localhost/").expect("static base URL");
    url.path_segments_mut().expect("hierarchical URL").push(raw);
    url.path()[1..].to_owned()
}

async fn require_mcp_module(state: &HubState, id: ModuleId) -> Result<(), ErrorData> {
    if state.modules.is_module_enabled(id).await && state.modules.is_module_ready(id).await {
        return Ok(());
    }
    if state.modules.is_module_discoverable(id).await {
        return Err(ErrorData::new(
            ErrorCode(-32054),
            format!("The '{id}' sidecar is not ready. Please retry after startup."),
            Some(json!({"code": "module_not_ready", "module": id, "retryable": true})),
        ));
    }
    Err(map_flock_err(
        flock_core::ModuleRequiredPayload::new(
            id,
            format!("module '{id}' is disabled or not running"),
        )
        .into_error(),
    ))
}

async fn run_vault_action(
    state: &Arc<HubState>,
    params: &FlockMemoryParams,
) -> Result<Value, ErrorData> {
    validate_memory_params(params)?;
    let scope = params.scope.as_deref().unwrap_or("global");
    let condition = params
        .if_match
        .as_deref()
        .map(memory_v2::if_match_header)
        .transpose()
        .map_err(map_flock_err)?;
    require_mcp_module(state, ModuleId::Memory).await?;
    match params.action {
        MemoryAction::VaultList | MemoryAction::Context | MemoryAction::Index => {
            let qs = build_vault_list_query(params);
            let mut path = match params.action {
                MemoryAction::Context => "/internal/context/notes".to_owned(),
                MemoryAction::Index => "/api/v1/sessiongraph/vault-search".to_owned(),
                _ => "/api/v1/sessiongraph/vault".to_owned(),
            };
            if !qs.is_empty() {
                path.push('?');
                path.push_str(&qs);
            }
            let proxied =
                memory_v2::call_memory_sidecar(state, http::Method::GET, &path, None, None, None)
                    .await
                    .map_err(map_flock_err)?;
            if !proxied.status.is_success() {
                return Err(map_memory_error(MemoryError::from_sidecar_response(
                    proxied.status,
                    &proxied.body,
                )));
            }
            if params.action == MemoryAction::Context {
                #[derive(Deserialize)]
                struct ContextNotes {
                    notes: Vec<VaultNote>,
                    more: bool,
                }
                let mut selected: ContextNotes =
                    serde_json::from_slice(&proxied.body).map_err(|e| {
                        ErrorData::internal_error(format!("invalid context: {e}"), None)
                    })?;
                let budget = params.max_tokens.unwrap_or(MEMORY_CONTEXT_MAX_TOKENS);
                let default = memory_context_response(&selected.notes, selected.more, budget)?;
                if params.adaptive != Some(true)
                    || default["truncated"] != true
                    || !default["noteIds"].is_array()
                {
                    return Ok(default);
                }
                // A note that fits the raw text allowance can overflow once
                // escaped. Use the same renderer for ranking and final output.
                selected.notes.sort_by_cached_key(|note| {
                    flock_sessiongraph::vault::adaptive_context_rank(
                        &note.scope,
                        &note.kind,
                        note.stale,
                        || mcp_context_note(note).fits(budget, selected.more),
                    )
                });
                return memory_context_response(&selected.notes, selected.more, budget);
            }
            if params.action == MemoryAction::Index {
                return serde_json::from_slice(&proxied.body).map_err(|e| {
                    ErrorData::internal_error(format!("invalid local search response: {e}"), None)
                });
            }
            let snapshot: MemoryVaultSnapshot =
                serde_json::from_slice(&proxied.body).map_err(|e| {
                    ErrorData::internal_error(format!("invalid memory snapshot: {e}"), None)
                })?;
            let end = params
                .offset
                .unwrap_or_default()
                .saturating_add(snapshot.notes.len());
            let more = end < snapshot.total;
            let mut response = json!(snapshot);
            response["hasMore"] = json!(more);
            response["nextOffset"] = json!(more.then_some(end));
            Ok(response)
        }
        MemoryAction::VaultSave => {
            let req = VaultUpsertRequest {
                id: params
                    .id
                    .clone()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                scope: scope.into(),
                kind: params.kind.clone().expect("validated type"),
                title: params.title.clone().unwrap_or_default(),
                content: params.content.clone().expect("validated content"),
                workspace: params.workspace.clone(),
                agent: params.agent.clone(),
                tags: params.tags.clone().unwrap_or_default(),
                draft: params.draft.unwrap_or_default(),
                staleness_days: params.staleness_days,
            };
            let body = serde_json::to_vec(&req)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            let proxied = memory_v2::call_memory_sidecar(
                state,
                http::Method::POST,
                "/api/v1/sessiongraph/vault",
                condition,
                Some("application/json"),
                Some(body),
            )
            .await
            .map_err(map_flock_err)?;
            if !proxied.status.is_success() {
                return Err(map_memory_error(MemoryError::from_sidecar_response(
                    proxied.status,
                    &proxied.body,
                )));
            }
            serde_json::from_slice(&proxied.body).map_err(|e| {
                ErrorData::internal_error(format!("invalid memory response: {e}"), None)
            })
        }
        MemoryAction::VaultDelete => {
            let id = params.id.as_deref().expect("validated id");
            let path = {
                let mut ser = url::form_urlencoded::Serializer::new(String::new());
                ser.append_pair("scope", scope);
                if let Some(ws) = &params.workspace {
                    ser.append_pair("workspace", ws);
                }
                if let Some(agent) = &params.agent {
                    ser.append_pair("agent", agent);
                }
                format!(
                    "/api/v1/sessiongraph/vault/{}?{}",
                    encode_path_segment(id),
                    ser.finish()
                )
            };
            let proxied = memory_v2::call_memory_sidecar(
                state,
                http::Method::DELETE,
                &path,
                condition,
                None,
                None,
            )
            .await
            .map_err(map_flock_err)?;
            if !proxied.status.is_success() {
                return Err(map_memory_error(MemoryError::from_sidecar_response(
                    proxied.status,
                    &proxied.body,
                )));
            }
            let mut response: Value = serde_json::from_slice(&proxied.body).map_err(|e| {
                ErrorData::internal_error(format!("invalid memory response: {e}"), None)
            })?;
            if let Some(obj) = response.as_object_mut() {
                obj.entry("id").or_insert_with(|| json!(id));
                obj.entry("deleted").or_insert_with(|| json!(true));
                obj.entry("warnings").or_insert_with(|| json!([]));
                if proxied
                    .headers
                    .get(memory_v2::SYNC_HEADER)
                    .and_then(|v| v.to_str().ok())
                    == Some("pending")
                {
                    obj.insert("warnings".into(), json!([memory_v2::SYNC_PENDING]));
                }
            }
            Ok(response)
        }
        MemoryAction::VaultConsolidate => {
            let req = ConsolidateRequest {
                dry_run: params.dry_run.unwrap_or_default(),
                prune_stale: params.prune_stale.unwrap_or_default(),
                scope: params.scope.clone(),
                kind: params.kind.clone(),
                workspace: params.workspace.clone(),
                agent: params.agent.clone(),
                id: params.id.clone(),
                query: params.query.clone(),
                stale_only: params.stale_only.unwrap_or_default(),
                staleness_days: params.staleness_days,
            };
            let body = serde_json::to_vec(&req)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
            let proxied = memory_v2::call_memory_sidecar(
                state,
                http::Method::POST,
                "/api/v1/sessiongraph/vault/consolidate",
                condition,
                Some("application/json"),
                Some(body),
            )
            .await
            .map_err(map_flock_err)?;
            if !proxied.status.is_success() {
                return Err(map_memory_error(MemoryError::from_sidecar_response(
                    proxied.status,
                    &proxied.body,
                )));
            }
            let mut result: Value = serde_json::from_slice(&proxied.body).map_err(|e| {
                ErrorData::internal_error(format!("invalid memory response: {e}"), None)
            })?;
            if let Some(obj) = result.as_object_mut() {
                if let Some(v) = obj.get("index_lines").cloned() {
                    obj.entry("indexLines").or_insert(v);
                }
                if let Some(v) = obj.get("index_bytes").cloned() {
                    obj.entry("indexBytes").or_insert(v);
                }
            }
            Ok(result)
        }
        _ => Err(sg_invalid("expected a vault action")),
    }
}

fn mcp_context_note(note: &VaultNote) -> McpContextNote<'_> {
    McpContextNote {
        id: &note.id,
        scope: &note.scope,
        kind: &note.kind,
        title: &note.title,
        content: &note.content,
    }
}

// Include escaped text, note IDs, whitespace and the counters in the exact MCP payload.
fn memory_context_response(
    notes: &[VaultNote],
    more: bool,
    max_tokens: usize,
) -> Result<Value, ErrorData> {
    let mut response = json!({"context": "", "noteIds": [], "tokens": 0, "truncated": more});
    let measure = |value: &mut Value| -> Result<usize, ErrorData> {
        flock_sessiongraph::vault::measure_mcp_context(value)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    };
    if measure(&mut response)? > max_tokens {
        // Drop optional metadata before giving up the entire context envelope.
        let truncated = more || !notes.is_empty();
        let mut compact = json!({"context": "", "truncated": truncated, "tokens": 0});
        if measure(&mut compact)? <= max_tokens {
            return Ok(compact);
        }
        for empty in [
            json!({"context":"", "truncated":truncated}),
            json!({"context":""}),
        ] {
            if serde_json::to_vec_pretty(&empty).expect("JSON value").len() <= max_tokens {
                return Ok(empty);
            }
        }
        return Ok(json!({}));
    }
    let mut context = String::new();
    let mut ids = Vec::new();
    for note in notes {
        ids.push(&note.id);
        if !context.is_empty() {
            context.push('\n');
        }
        let start = context.len();
        mcp_context_note(note).append_to(&mut context, max_tokens);
        let mut candidate =
            json!({"context": context, "noteIds": ids, "tokens": 0, "truncated": more});
        if measure(&mut candidate)? <= max_tokens {
            response = candidate;
            continue;
        }
        response["truncated"] = json!(true);
        measure(&mut response)?;
        // Binary search character boundaries in the bounded final note.
        let ends: Vec<_> = context[start..]
            .char_indices()
            .map(|(i, _)| start + i)
            .collect();
        // The separator or a bare ellipsis isn't evidence of another note.
        let (mut lo, mut hi) = (1, ends.len());
        candidate["truncated"] = json!(true);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            candidate["context"] = json!(format!("{}…", &context[..ends[mid]]));
            if measure(&mut candidate)? <= max_tokens {
                response = candidate.clone();
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        break;
    }
    Ok(response)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlockScheduleParams {
    #[schemars(extend("enum" = ["create", "list", "get", "update", "delete", "run_now", "runs"]))]
    pub operation: String,
    /// Required except for create and list.
    pub id: Option<String>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    /// Once uses Unix milliseconds, interval uses seconds, cron uses five fields.
    #[schemars(with = "Option<ScheduleTriggerSchema>")]
    pub trigger: Option<flock_core::ScheduleTrigger>,
    pub prompt: Option<String>,
    /// Ordered routes. Use distinct existing session IDs for multiple sessions on one peer.
    #[schemars(with = "Option<Vec<McpTargetRoute>>")]
    pub targets: Option<Vec<TargetRoute>>,
    #[schemars(with = "Option<ScheduleRoomModeSchema>")]
    pub room_mode: Option<flock_core::ScheduleRoomMode>,
    pub room_id: Option<String>,
    #[serde(default)]
    pub clear_room_id: bool,
    pub default_cwd: Option<String>,
    #[serde(default)]
    pub clear_default_cwd: bool,
    /// Recent runs for get or runs, default 50.
    #[schemars(range(min = 1))]
    pub limit: Option<usize>,
}

#[derive(JsonSchema)]
#[schemars(tag = "kind", rename_all = "snake_case")]
#[allow(dead_code)]
enum ScheduleTriggerSchema {
    Once {
        run_at_ms: i64,
    },
    Interval {
        every_secs: u64,
    },
    Cron {
        expr: String,
        timezone: Option<String>,
    },
}

#[derive(JsonSchema)]
#[schemars(rename_all = "snake_case")]
#[allow(dead_code)]
enum ScheduleRoomModeSchema {
    ReuseBoundRoom,
    NewRoomPerRun,
}

impl FlockScheduleParams {
    async fn execute(self, state: &Arc<HubState>) -> flock_core::Result<Value> {
        use crate::schedules;
        use flock_core::{CreateScheduleRequest, FlockError, UpdateScheduleRequest};

        let missing = |field: &str| FlockError::InvalidRequest(format!("missing {field}"));
        let id = || self.id.as_deref().ok_or_else(|| missing("id"));
        match self.operation.as_str() {
            "create" => {
                if self.clear_room_id || self.clear_default_cwd {
                    return Err(FlockError::InvalidRequest(
                        "clear flags require update".into(),
                    ));
                }
                let req = CreateScheduleRequest {
                    name: self.name.ok_or_else(|| missing("name"))?,
                    enabled: self.enabled.unwrap_or(true),
                    trigger: self.trigger.ok_or_else(|| missing("trigger"))?,
                    prompt: self.prompt.ok_or_else(|| missing("prompt"))?,
                    targets: self.targets.ok_or_else(|| missing("targets"))?,
                    room_mode: self.room_mode.unwrap_or_default(),
                    room_id: self.room_id,
                    default_cwd: self.default_cwd,
                };
                Ok(json!(schedules::create_schedule_op(state, &req)?))
            }
            "list" => schedules::list_schedules_op(state),
            "get" => schedules::get_schedule_op(state, id()?, self.limit),
            "update" => {
                let req = UpdateScheduleRequest {
                    name: self.name,
                    enabled: self.enabled,
                    trigger: self.trigger,
                    prompt: self.prompt,
                    targets: self.targets,
                    room_mode: self.room_mode,
                    room_id: self.room_id,
                    clear_room_id: self.clear_room_id,
                    default_cwd: self.default_cwd,
                    clear_default_cwd: self.clear_default_cwd,
                };
                Ok(json!(
                    schedules::update_schedule_op(state, id()?, &req).await?
                ))
            }
            "delete" => schedules::delete_schedule_op(state, id()?).await,
            "run_now" => Ok(json!(schedules::run_schedule_now_op(state, id()?).await?)),
            "runs" => schedules::list_schedule_runs_op(state, id()?, self.limit),
            _ => Err(FlockError::InvalidRequest(
                "unknown schedule operation".into(),
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FlockWorktreeParams {
    /// One of create, list, status, remove, gc, or merge.
    #[schemars(extend("enum" = ["create", "list", "status", "remove", "gc", "merge"]))]
    pub operation: String,
    /// Worktree ID or name for status, remove, and merge. Supply repo_root for ambiguous names.
    pub id: Option<String>,
    /// Repository root required for create. Scopes list, gc, and name lookups.
    pub repo_root: Option<String>,
    /// With room_id, bind the new checkout to one canonical room member.
    pub peer_id: Option<String>,
    /// New worktree name, required for create.
    pub name: Option<String>,
    pub branch: Option<String>,
    pub base_ref: Option<String>,
    /// Merge target, defaulting to the recorded base ref.
    pub into_branch: Option<String>,
    /// Optional checkout destination for create.
    pub path: Option<String>,
    pub sparse_paths: Option<Vec<String>>,
    /// Artifact handling for create.
    #[schemars(extend("enum" = ["cow", "symlink", "shared", "skip", null]))]
    pub artifact_mode: Option<String>,
    pub no_artifacts: Option<bool>,
    pub ff_only: Option<bool>,
    /// Allow remove to discard uncommitted changes and unmerged commits.
    pub force: Option<bool>,
    pub keep_branch: Option<bool>,
    /// Preview gc without removing checkouts, changing records, or pruning Git entries.
    pub dry_run: Option<bool>,
    /// Lifetime from creation in seconds. A gc override takes precedence over the recorded TTL.
    pub ttl_secs: Option<u64>,
    /// Limit gc to worktrees merged into their recorded base.
    pub merged_only: Option<bool>,
    pub room_id: Option<String>,
    pub goal_id: Option<String>,
    pub session_id: Option<String>,
}

fn worktree_invalid(message: impl Into<String>) -> ErrorData {
    map_flock_err(flock_core::FlockError::InvalidRequest(message.into()))
}

fn opt_trimmed(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn worktree_required<'a>(value: Option<&'a str>, field: &str) -> Result<&'a str, ErrorData> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| worktree_invalid(format!("A non-empty {field} is required")))
}

fn worktree_request(params: FlockWorktreeParams) -> Result<CreateWorktreeRequest, ErrorData> {
    let repo_root = worktree_required(params.repo_root.as_deref(), "repo_root")?;
    let name = worktree_required(params.name.as_deref(), "name")?;
    let mode = params.artifact_mode.map(|s| s.trim().to_ascii_lowercase());
    let artifact_mode = match mode.as_deref() {
        None => None,
        Some("cow") => Some(WorktreeArtifactMode::Cow),
        Some("symlink") => Some(WorktreeArtifactMode::Symlink),
        Some("shared") => Some(WorktreeArtifactMode::Shared),
        Some("skip") => Some(WorktreeArtifactMode::Skip),
        Some(_) => {
            return Err(worktree_invalid(
                "artifact_mode must be cow, symlink, shared, or skip",
            ));
        }
    };
    Ok(CreateWorktreeRequest {
        repo_root: repo_root.into(),
        name: name.into(),
        branch: opt_trimmed(params.branch),
        base_ref: opt_trimmed(params.base_ref),
        path: opt_trimmed(params.path),
        sparse_paths: params.sparse_paths.unwrap_or_default(),
        artifact_mode,
        no_artifacts: params.no_artifacts.unwrap_or(false),
        ttl_secs: params.ttl_secs,
        room_id: opt_trimmed(params.room_id),
        goal_id: opt_trimmed(params.goal_id),
        session_id: opt_trimmed(params.session_id),
    })
}

async fn run_worktree(
    state: &Arc<HubState>,
    params: FlockWorktreeParams,
) -> Result<Value, ErrorData> {
    use crate::worktrees as service;
    let operation = params.operation.trim().to_ascii_lowercase();
    let root = params.repo_root.as_deref();
    match operation.as_str() {
        "create" => {
            let peer = opt_trimmed(params.peer_id.clone());
            let request = worktree_request(params)?;
            require_mcp_module(state, ModuleId::Worktree).await?;
            Ok(json!(
                service::create_for_member(state, request, peer)
                    .await
                    .map_err(map_flock_err)?
            ))
        }
        "list" => {
            require_mcp_module(state, ModuleId::Worktree).await?;
            let root = service::normalize_repo_filter(root).map_err(map_flock_err)?;
            let records = state
                .store
                .list_worktrees(
                    root.as_deref(),
                    opt_trimmed(params.room_id).as_deref(),
                    opt_trimmed(params.goal_id).as_deref(),
                )
                .map_err(map_flock_err)?;
            let views = service::inspect_records(state, records)
                .await
                .map_err(map_flock_err)?;
            Ok(json!({"worktrees":views}))
        }
        "gc" => {
            let repo_root = service::normalize_repo_filter(root).map_err(map_flock_err)?;
            require_mcp_module(state, ModuleId::Worktree).await?;
            let req = flock_core::WorktreeGcRequest {
                repo_root,
                dry_run: params.dry_run.unwrap_or(false),
                merged_only: params.merged_only.unwrap_or(false),
                ttl_secs: params.ttl_secs,
            };
            Ok(json!(
                service::gc_registered(state, req)
                    .await
                    .map_err(map_flock_err)?
            ))
        }
        "status" | "merge" | "remove" => {
            let id = worktree_required(params.id.as_deref(), "id")?;
            require_mcp_module(state, ModuleId::Worktree).await?;
            let record = service::resolve_worktree_record(state, id, root)
                .await
                .map_err(map_flock_err)?;
            match operation.as_str() {
                "status" => Ok(json!(
                    service::inspect_record_status(state, record)
                        .await
                        .map_err(map_flock_err)?
                )),
                "merge" => {
                    let req = flock_core::WorktreeMergeRequest {
                        into_branch: opt_trimmed(params.into_branch),
                        ff_only: params.ff_only.unwrap_or(false),
                    };
                    Ok(json!(
                        service::merge_record(state, record, req)
                            .await
                            .map_err(map_flock_err)?
                    ))
                }
                _ => service::remove_registered(
                    state,
                    &record,
                    params.force.unwrap_or(false),
                    params.keep_branch.unwrap_or(false),
                )
                .await
                .map_err(|e| match e {
                    service::SidecarCallError::Dirty(msg) => ErrorData::invalid_params(
                        format!(
                            "{msg}; has uncommitted changes or untracked files; re-run with force=true (--force) to remove it"
                        ),
                        Some(json!({ "code": "dirty" })),
                    ),
                    service::SidecarCallError::Unmerged(msg) => ErrorData::invalid_params(
                        format!(
                            "{msg}; has unmerged commits; re-run with force=true (--force) to remove it"
                        ),
                        Some(json!({ "code": "unmerged" })),
                    ),
                    service::SidecarCallError::Changed(msg) => ErrorData::invalid_params(
                        msg, Some(json!({ "code": "conflict" })),
                    ),
                    service::SidecarCallError::Flock(err) => map_flock_err(err),
                }),
            }
        }
        _ => Err(worktree_invalid(format!(
            "Unknown worktree operation '{}'; expected create, list, status, remove, gc, or merge",
            params.operation
        ))),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RequestApprovalParams {
    /// Target Flock room ID where the approval indicator will appear.
    pub room_id: String,
    /// Concise title shown in the room approval prompt.
    pub title: String,
    /// Detailed context explaining what is being approved.
    pub detail: String,
    /// Optional approval kind: command | file_change | permissions | elicitation | custom.
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional timeout in seconds (default 300, clamped to 1..=3600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Optional caller peer ID (resolved automatically from MCP header/query when omitted).
    #[serde(default)]
    pub from_peer: Option<String>,
    /// Optional caller session ID.
    #[serde(default)]
    pub from_session: Option<String>,
}

#[tool_router]
impl FlockMcpServer {
    #[tool(
        description = "List all registered Flock peers, their online status, aliases, capabilities, inbound delivery mode (push_gui, push_cli, or pull_inbox), permissions, and global pause state."
    )]
    pub async fn flock_roster(&self) -> Result<CallToolResult, ErrorData> {
        let peers = self
            .state
            .build_peer_summaries()
            .await
            .map_err(map_flock_err)?;
        let global_paused = self.state.store.is_paused().map_err(map_flock_err)?;
        json_result(json!({
            "peers": peers,
            "global_paused": global_paused,
        }))
    }

    #[tool(
        description = "List known sessions/conversations (with Idle/Busy state) and known `workspaces` (including registered IDE/harness projects even before any session exists) for a given Flock peer ID or alias. `updated_at` is Unix seconds."
    )]
    pub async fn flock_list_sessions(
        &self,
        Parameters(params): Parameters<ListSessionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let canonical_peer_id = resolve_peer_token(&self.state, &params.peer_id);
        let run_state = match params
            .run_state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some(raw) => {
                let parsed: RunState =
                    serde_json::from_value(Value::String(raw.to_string())).map_err(|_| {
                        ErrorData::invalid_params(
                            format!("invalid run_state '{raw}'; expected idle|busy|waiting_approval|offline"),
                            None,
                        )
                    })?;
                Some(parsed)
            }
        };

        let filter = SessionFilter {
            workspace_path: params.workspace_path,
            query: params.query,
            run_state,
            limit: Some(params.limit.unwrap_or(25).clamp(1, 200)),
            offset: params.offset,
        };
        let sessions = self
            .state
            .list_sessions_filtered_for_peer(&canonical_peer_id, &filter)
            .await
            .map_err(map_flock_err)?;
        let workspaces = self
            .state
            .list_known_workspaces_for_peer(&canonical_peer_id, &sessions, 25)
            .await;
        json_result(json!({
            "peer_id": canonical_peer_id,
            "sessions": sessions,
            "workspaces": workspaces,
        }))
    }

    #[tool(
        description = "Send a non-blocking message to one or more Flock peer targets (by peer ID or alias, or \"human\"). Supports optional per-target `model` override (passed per invocation via CLI/RPC without modifying any local config file; omit to keep the harness default). For a new code or repository task, use session_strategy={\"kind\":\"new\",\"cwd\":\"/abs/path\"} or {\"kind\":\"existing\",\"session_id\":\"...\"}. For a reply to an existing room message, include room_id and reply_to, omit session_strategy for automatic reply affinity, or use {\"kind\":\"existing\",\"session_id\":\"<sender_session_id>\"}. Never use {\"kind\":\"new\"} for replies. Responses include `hints` when workspace info is missing."
    )]
    pub async fn flock_send(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SendParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let from_peer = resolve_mcp_send_caller(
            &self.state,
            &ctx,
            params.from_peer.as_deref(),
            params.from_session.as_deref(),
            params.room_id.as_deref(),
        )?;

        let mut targets = Vec::with_capacity(params.targets.len());
        for t in params.targets {
            let strategy: SessionStrategy = match t.session_strategy {
                None => SessionStrategy::Auto,
                Some(v) => serde_json::from_value(v).map_err(|e| {
                    ErrorData::invalid_params(format!("invalid session_strategy: {e}"), None)
                })?,
            };
            targets.push(TargetRoute {
                peer_id: t.peer_id,
                session_strategy: strategy,
                model: t.model,
            });
        }

        let attachments = params.attachments.map(|list| {
            list.into_iter()
                .map(|a| Attachment {
                    name: a.name,
                    mime_type: a.mime_type,
                    uri: a.uri,
                    text: a.text,
                })
                .collect()
        });

        let resp = validate_and_enqueue_channel(
            &self.state,
            ChannelSendRequest {
                channel_id: params.channel_id,
                channel_peers: params.channel_peers,
                request: SendMessageRequest {
                    from_peer: Some(from_peer),
                    from_session: params.from_session,
                    room_id: params.room_id,
                    room_title: params.room_title,
                    targets,
                    content: params.content,
                    reply_to: params.reply_to,
                    attachments,
                },
            },
        )
        .await
        .map_err(map_flock_err)?;

        json_result(
            serde_json::to_value(&resp)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?,
        )
    }

    #[tool(description = "Fetch recent message history and room metadata for a Flock room.")]
    pub async fn flock_room_history(
        &self,
        Parameters(params): Parameters<RoomHistoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let room = self
            .state
            .store
            .get_room(&params.room_id)
            .map_err(map_flock_err)?
            .ok_or_else(|| {
                ErrorData::invalid_params(format!("unknown room '{}'", params.room_id), None)
            })?;
        let limit = params.limit.unwrap_or(50).clamp(1, 500);
        let messages = self
            .state
            .store
            .list_room_channel_history(&params.room_id, params.channel_id.as_deref(), limit)
            .map_err(map_flock_err)?;
        json_result(json!({
            "room": room,
            "messages": messages,
        }))
    }

    #[tool(
        description = "Get, set or clear a room summary. Returns the Room with summary and summary_rev. Set requires content. Writes require a room member or human and accept base_rev for conflict detection."
    )]
    pub async fn flock_room_summary(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<RoomSummaryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let role = auth_role_from_ctx(&ctx);
        let room = match params.operation {
            RoomSummaryOperation::Get => {
                if role == AuthRole::Federation {
                    return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                        "federation credentials cannot access local room summaries".into(),
                    )));
                }
                crate::routes::lookup_room(&self.state, &params.room_id)
            }
            RoomSummaryOperation::Set | RoomSummaryOperation::Clear => {
                let peer = caller_peer_from_ctx(&self.state, &ctx)?;
                crate::routes::write_room_summary(
                    &self.state,
                    &params.room_id,
                    role,
                    peer.as_deref(),
                    params.fields,
                    params.operation == RoomSummaryOperation::Clear,
                )
                .await
            }
        }
        .map_err(map_flock_err)?;
        json_result(json!(room))
    }

    #[tool(
        description = "Report current session run state (idle, busy, waiting_approval, offline) to Flock."
    )]
    pub async fn flock_report_status(
        &self,
        Parameters(params): Parameters<ReportStatusParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let run_state: RunState = serde_json::from_value(Value::String(params.run_state.clone()))
            .map_err(|_| {
            ErrorData::invalid_params(
                format!(
                    "invalid run_state '{}'; expected idle|busy|waiting_approval|offline",
                    params.run_state
                ),
                None,
            )
        })?;

        let canonical_peer_id = resolve_peer_token(&self.state, &params.peer_id);
        let session = SessionRef {
            peer_id: canonical_peer_id.clone(),
            session_id: params.session_id.clone(),
            title: params.title,
            workspace_path: params.workspace_path,
            run_state,
            updated_at: now_unix_secs(),
            summary: params.summary,

            stalled: false,
            busy_since: None,
        };
        self.state
            .store
            .upsert_session(&session)
            .map_err(map_flock_err)?;
        let stored = self
            .state
            .store
            .get_session(&canonical_peer_id, &params.session_id)
            .map_err(map_flock_err)?
            .unwrap_or(session);
        self.state
            .broadcast_ui(WsUiEvent::SessionUpdated(stored.clone()));
        self.state.broadcast_peer_update(&canonical_peer_id).await;
        self.state.queue_notify.notify_one();
        if stored.run_state == RunState::Idle {
            self.state
                .schedule_background_index_with_delay(std::time::Duration::from_secs(5));
        }

        json_result(json!({
            "ok": true,
            "session": stored,
        }))
    }

    #[tool(
        description = "Query or index SessionGraph. Sources include dsh, antigravity, chatgpt, claude, grok, codebuddy, kimi, pi, qoder, zcode and flock_rooms. L1 recall returns compact BM25 + vector cards (sessionId, startSeq, endSeq). Default search returns entry hits, mode=cards delegates to recall. L2 timeline orders sessions. L3 session uses session_id and around_seq or start_seq/end_seq with fold_tools=true and bounded max_chars. L4 event with seq=eventSeq reveals exact evidence. trace follows lineage, touched lists files, workspaces includes registered projects, status inspects the index, and index refreshes it. node defaults to local, all explicitly fans out, or select a hub ID/prefix."
    )]
    pub async fn flock_sessiongraph(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(mut params): Parameters<SessionGraphParams>,
    ) -> Result<CallToolResult, ErrorData> {
        params.normalize_and_validate(auth_role_from_ctx(&ctx))?;
        let node = params.node.take();
        let operation = params.operation.clone().unwrap_or_default();
        let offset = params.offset.unwrap_or_default();
        let max_snippet_chars = params.max_snippet_chars;
        let mut res = self
            .state
            .federation
            .query_federated_sessiongraph(&self.state, params.into_query(), node.as_deref())
            .await
            .map_err(map_sg_err)?;
        normalize_sessiongraph_response(&mut res, &operation, offset, max_snippet_chars);
        json_result(res)
    }

    #[tool(
        description = "Progressive retrieval: L1 index (cards/search for history, vault for published local notes, combined for both with an exact workspace path), L2 timeline, L3 details (folded tools), L4 evidence (event with optional windows). Load context for a new session within 1000 tokens. Manage local Markdown notes under <flock_home>/memory/ with vault_list, vault_save, vault_delete and vault_consolidate. Use if_match for conditional writes and dry_run=true to preview consolidation."
    )]
    pub async fn flock_memory(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<FlockMemoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        // Index and its timeline/details/evidence follow-ups use the built-in
        // SessionGraph and retain its role checks even without the vault sidecar.
        if let Some(graph) = params.graph_params()? {
            return self.flock_sessiongraph(ctx, Parameters(graph)).await;
        }
        let role = auth_role_from_ctx(&ctx);
        match (params.action, role) {
            (
                MemoryAction::Index | MemoryAction::VaultList | MemoryAction::Context,
                AuthRole::Admin | AuthRole::Peer,
            ) => {}
            // REST protects all mutations, including consolidation previews.
            _ => require_admin(role)?,
        }
        let value = run_vault_action(&self.state, &params).await?;
        json_result(value)
    }

    #[tool(
        description = "Long-poll wait for incoming Flock messages or Goal progress. Supports ALL peers: pass `goal_id` (or `room_id` + optional `after_message_id`) to wait for Goal events or room replies (returns `status_snapshot` on timeout so long tasks can safely re-arm), omit both on Antigravity for native `session_id` background wakeup (300s default, up to 1800s), or omit on other peers for pull-inbox."
    )]
    pub async fn flock_wait_inbox(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<WaitInboxParams>,
    ) -> Result<CallToolResult, ErrorData> {
        struct ActiveWaiterGuard(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for ActiveWaiterGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
        self.state
            .active_waiters
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _waiter_guard = ActiveWaiterGuard(Arc::clone(&self.state.active_waiters));
        if params.channel_id.is_some()
            && (params.room_id.as_deref().is_none_or(|r| r.trim().is_empty())
                || params.goal_id.as_deref().is_some_and(|g| !g.trim().is_empty()))
        {
            return Err(ErrorData::invalid_params("channel_id requires a room wait", None));
        }

        let caller_peer = params
            .peer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| resolve_peer_token(&self.state, raw))
            .or(caller_peer_from_ctx(&self.state, &ctx)?);

        if let Some(goal_id) = params
            .goal_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let detail = self
                .state
                .store
                .get_goal_detail(goal_id)
                .map_err(map_flock_err)?
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        format!("unknown goal '{goal_id}'"),
                        Some(json!({ "code": "not_found" })),
                    )
                })?;
            let default_secs = if caller_peer.as_deref() == Some("antigravity") {
                DEFAULT_ANTIGRAVITY_WAIT_SECS
            } else {
                DEFAULT_PULL_INBOX_WAIT_SECS
            };
            let timeout_secs = params
                .timeout_secs
                .unwrap_or(default_secs)
                .clamp(1, MAX_WAIT_INBOX_SECS);
            let after_opt = params
                .after_message_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if after_opt.is_none() && detail.goal.status.is_terminal() {
                let recent = self
                    .state
                    .store
                    .list_room_messages_in_channel(&detail.goal.room_id, flock_core::MAIN_CHANNEL_ID, 5)
                    .unwrap_or_default();
                return json_result(json!({
                    "goal_id": detail.goal.id,
                    "room_id": detail.goal.room_id,
                    "peer_id": caller_peer,
                    "timed_out": false,
                    "messages": crate::routes::format_wait_messages_json(&recent, flock_core::MAIN_CHANNEL_ID),
                    "goal": crate::inbox::compact_goal_snapshot(&detail),
                }));
            }

            let res = self
                .state
                .hub_inbox
                .wait_room_messages(
                    &self.state.store,
                    &detail.goal.room_id,
                    caller_peer.as_deref(),
                    params.session_id.as_deref(),
                    after_opt,
                    timeout_secs,
                )
                .await
                .map_err(map_flock_err)?;
            if !res.messages.is_empty()
                && let Some(ref peer_id) = caller_peer
            {
                let ids: Vec<String> = res.messages.iter().map(|m| m.id.clone()).collect();
                crate::inbox::ack_consumed_room_deliveries(
                    &self.state,
                    peer_id,
                    params.session_id.as_deref(),
                    &detail.goal.room_id,
                    &ids,
                )
                .await;
            }
            let latest_detail = self
                .state
                .store
                .get_goal_detail(goal_id)
                .map_err(map_flock_err)?
                .unwrap_or(detail);
            let messages = crate::routes::format_wait_messages_json(&res.messages, flock_core::MAIN_CHANNEL_ID);
            let mut payload = json!({
                "goal_id": latest_detail.goal.id,
                "room_id": latest_detail.goal.room_id,
                "peer_id": res.peer_id,
                "timed_out": res.timed_out,
                "messages": messages,
                "goal": crate::inbox::compact_goal_snapshot(&latest_detail),
            });
            if res.timed_out {
                let snapshot = crate::inbox::build_room_wait_snapshot(
                    &self.state,
                    &latest_detail.goal.room_id,
                    caller_peer.as_deref(),
                )
                .await;
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("status_snapshot".to_string(), snapshot);
                }
            }
            return json_result(payload);
        }

        if let Some(room_id) = params
            .room_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let default_secs = if caller_peer.as_deref() == Some("antigravity") {
                DEFAULT_ANTIGRAVITY_WAIT_SECS
            } else {
                DEFAULT_PULL_INBOX_WAIT_SECS
            };
            let timeout_secs = params
                .timeout_secs
                .unwrap_or(default_secs)
                .clamp(1, MAX_WAIT_INBOX_SECS);
            let channel_id = params.channel_id.as_deref().unwrap_or(flock_core::MAIN_CHANNEL_ID);
            let res = self
                .state
                .hub_inbox
                .wait_room_messages_in_channel(
                    &self.state.store,
                    room_id,
                    channel_id,
                    caller_peer.as_deref(),
                    params.session_id.as_deref(),
                    params.after_message_id.as_deref(),
                    timeout_secs,
                )
                .await
                .map_err(map_flock_err)?;
            if !res.messages.is_empty()
                && let Some(ref peer_id) = caller_peer
            {
                let ids: Vec<String> = res.messages.iter().map(|m| m.id.clone()).collect();
                crate::inbox::ack_consumed_channel_deliveries(
                    &self.state,
                    peer_id,
                    params.session_id.as_deref(),
                    room_id,
                    channel_id,
                    &ids,
                )
                .await;
            }
            let messages = crate::routes::format_wait_messages_json(&res.messages, channel_id);
            let mut payload = json!({
                "room_id": res.room_id,
                "channel_id": channel_id,
                "peer_id": res.peer_id,
                "timed_out": res.timed_out,
                "messages": messages,
            });
            if res.timed_out {
                let snapshot = crate::inbox::build_channel_wait_snapshot(
                    &self.state,
                    room_id,
                    channel_id,
                    caller_peer.as_deref(),
                )
                .await;
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("status_snapshot".to_string(), snapshot);
                }
            }
            return json_result(payload);
        }

        if let Some(ref peer) = caller_peer
            && peer != "antigravity"
        {
            let timeout_secs = params
                .timeout_secs
                .unwrap_or(DEFAULT_PULL_INBOX_WAIT_SECS)
                .clamp(1, MAX_WAIT_INBOX_SECS);
            let res = self
                .state
                .hub_inbox
                .wait_peer_inbox(peer, timeout_secs)
                .await;
            let messages = format_wait_messages(&self.state, &res.messages);
            return json_result(json!({
                "peer_id": res.peer_id,
                "timed_out": res.timed_out,
                "messages": messages,
            }));
        }

        let adapter = self.state.antigravity_adapter();
        let session_id = match params.session_id.as_deref() {
            Some(sid) => sid.to_string(),
            None => resolve_latest_antigravity_session(&self.state, &adapter)
                .await
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        "session_id was omitted and no active Antigravity session is registered yet; pass session_id explicitly or pass room_id/goal_id for room/goal waiting",
                        None,
                    )
                })?,
        };
        let timeout_secs = params
            .timeout_secs
            .unwrap_or(DEFAULT_ANTIGRAVITY_WAIT_SECS)
            .clamp(1, MAX_WAIT_INBOX_SECS);
        let resp = adapter
            .wait_inbox(&session_id, timeout_secs)
            .await
            .map_err(map_flock_err)?;
        let messages = format_wait_messages(&self.state, &resp.messages);
        let mut payload = json!({
            "session_id": resp.session_id,
            "timed_out": resp.timed_out,
            "messages": messages,
        });
        if resp.timed_out {
            let snapshot =
                crate::inbox::build_session_wait_snapshot(&self.state, &resp.session_id).await;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("status_snapshot".to_string(), snapshot);
            }
        }
        json_result(payload)
    }

    #[tool(
        description = "List MCP servers and cached tool names/descriptions exposed to the calling harness through Flock's unified MCP gateway."
    )]
    pub async fn flock_mcp_list(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = mcp_gateway_caller(&self.state, &ctx)?;
        let res = self
            .state
            .mcp_hub
            .list_tools_for_peer(
                peer_id.as_deref(),
                params.server.as_deref(),
                params.query.as_deref(),
            )
            .await
            .map_err(map_flock_err)?;
        json_result(res)
    }

    #[tool(
        description = "Fetch the full inputSchema and description for a specific tool on a Flock-managed MCP server."
    )]
    pub async fn flock_mcp_schema(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpSchemaParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = mcp_gateway_caller(&self.state, &ctx)?;
        let res = self
            .state
            .mcp_hub
            .get_tool_schema_for_peer(peer_id.as_deref(), &params.server, &params.tool)
            .await
            .map_err(map_flock_err)?;
        json_result(res)
    }

    #[tool(
        description = "Invoke a tool on a Flock-managed MCP server by server ID, tool name, and JSON arguments."
    )]
    pub async fn flock_mcp_call(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpCallParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = mcp_gateway_caller(&self.state, &ctx)?;
        let args = params
            .arguments
            .map(Value::Object)
            .unwrap_or_else(|| json!({}));
        let res = self
            .state
            .mcp_hub
            .call_tool_for_peer(peer_id.as_deref(), &params.server, &params.tool, args)
            .await
            .map_err(map_flock_err)?;
        let failed = res["isError"] == true;
        let mut reply = json_result(res)?;
        if failed {
            reply.is_error = Some(true);
        }
        Ok(reply)
    }

    #[tool(
        description = "Manage multi-peer Goal DAGs (timestamps in Unix ms): operation='create' (submit DAG with blocked_by, optional parent_goal_id/parent_task_id, lock_key, verify_cmd, loop), 'get'/'list' (inspect by goal_id/room_id with optional compact=true, or list summaries), 'report' (assigned worker reports done/continue with handoff/needs_input/failed and gets a compact receipt), or 'control' (approve/skip_verify [human only], answer/retry/pause/resume/cancel [origin/parent-origin/human], or renew_lease [worker/origin/human])."
    )]
    pub async fn flock_goal(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<GoalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        match params.operation {
            GoalOperationParam::Create => {
                let caller = goal_caller_from_mcp_ctx(&self.state, &ctx)?;
                let title = params
                    .title
                    .ok_or_else(|| ErrorData::invalid_params("create requires title", None))?;
                let description = params.description.ok_or_else(|| {
                    ErrorData::invalid_params("create requires description", None)
                })?;
                let workspace_path = params.workspace_path.ok_or_else(|| {
                    ErrorData::invalid_params("create requires workspace_path", None)
                })?;
                let raw_tasks = params.tasks.ok_or_else(|| {
                    ErrorData::invalid_params("create requires tasks array", None)
                })?;
                let callback_mode = params.callback_mode.map(GoalCallbackModeParam::into_mode);
                let tasks = raw_tasks
                    .into_iter()
                    .map(|t| {
                        let fallback_title = t
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(t.key.trim())
                            .to_string();
                        GoalTaskInput {
                            loop_config: t.loop_config,
                            key: t.key,
                            title: fallback_title,
                            instruction: t.instruction,
                            assignee_peer: t.assignee_peer,
                            blocked_by: t.blocked_by,
                            workspace_path: t.workspace_path,
                            projection: t.projection.map(|p| flock_core::ProjectionRef {
                                projection_id: p.projection_id,
                                base_revision: p.base_revision,
                            }),
                            lock_key: t.lock_key,
                            verify_cmd: t.verify_cmd,
                            model: t.model,
                        }
                    })
                    .collect();

                let effective_from_session = match params
                    .from_session
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(sid) => Some(sid.to_string()),
                    None if caller.as_str() == "antigravity" => {
                        let adapter = self.state.antigravity_adapter();
                        resolve_latest_antigravity_session(&self.state, &adapter).await
                    }
                    None => None,
                };

                let req = CreateGoalRequest {
                    title,
                    description,
                    acceptance: params.acceptance,
                    workspace_path,
                    from_peer: Some(caller.as_str().to_string()),
                    from_session: effective_from_session,
                    callback_mode,
                    lease_timeout_secs: params.lease_timeout_secs,
                    parent_goal_id: params.parent_goal_id,
                    parent_task_id: params.parent_task_id,
                    tasks,
                };
                let detail = crate::goal::validate_and_create_goal(&self.state, &caller, req)
                    .await
                    .map_err(map_flock_err)?;
                let wait_cursor = self
                    .state
                    .store
                    .list_room_messages_in_channel(&detail.goal.room_id, flock_core::MAIN_CHANNEL_ID, 1)
                    .ok()
                    .and_then(|mut v| v.pop())
                    .map(|m| m.id);
                let mut out = serde_json::to_value(detail).unwrap_or(Value::Null);
                if let (Some(obj), Some(cursor)) = (out.as_object_mut(), wait_cursor) {
                    obj.insert("wait_cursor".to_string(), Value::String(cursor));
                }
                json_result(out)
            }
            GoalOperationParam::Get | GoalOperationParam::List => {
                let compact_view = params.compact.unwrap_or(false);
                if let Some(gid) = params
                    .goal_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let detail = self
                        .state
                        .store
                        .get_goal_detail(gid)
                        .map_err(map_flock_err)?
                        .ok_or_else(|| {
                            ErrorData::invalid_params(
                                format!("unknown goal '{gid}'"),
                                Some(json!({ "code": "not_found" })),
                            )
                        })?;
                    return if compact_view {
                        json_result(compact_goal_detail_json(&detail))
                    } else {
                        json_result(serde_json::to_value(detail).unwrap_or(Value::Null))
                    };
                }
                if let Some(rid) = params
                    .room_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let detail = self
                        .state
                        .store
                        .get_goal_by_room(rid)
                        .map_err(map_flock_err)?
                        .ok_or_else(|| {
                            ErrorData::invalid_params(
                                format!("no goal associated with room '{rid}'"),
                                Some(json!({ "code": "not_found" })),
                            )
                        })?;
                    return if compact_view {
                        json_result(compact_goal_detail_json(&detail))
                    } else {
                        json_result(serde_json::to_value(detail).unwrap_or(Value::Null))
                    };
                }
                let filter = params.status_filter.map(GoalStatusFilterParam::into_status);
                let details = self
                    .state
                    .store
                    .list_goal_details(filter)
                    .map_err(map_flock_err)?;
                let compact: Vec<Value> = details
                    .into_iter()
                    .map(|d| {
                        let done_count = d
                            .tasks
                            .iter()
                            .filter(|t| t.status == GoalTaskStatus::Done)
                            .count();
                        let attention: Vec<Value> = d
                            .tasks
                            .iter()
                            .filter(|t| {
                                matches!(
                                    t.status,
                                    GoalTaskStatus::NeedsInput
                                        | GoalTaskStatus::NeedsReview
                                        | GoalTaskStatus::Failed
                                )
                            })
                            .map(|t| {
                                let value = json!({
                                    "task_id": t.id,
                                    "key": t.key,
                                    "title": t.title,
                                    "status": t.status,
                                    "assignee_peer": t.assignee_peer,
                                    "question": t.question,
                                });
                                crate::inbox::with_loop_progress(value, t)
                            })
                            .collect();
                        json!({
                            "goal_id": d.goal.id,
                            "title": d.goal.title,
                            "status": d.goal.status,
                            "room_id": d.goal.room_id,
                            "origin_peer": d.goal.origin_peer,
                            "origin_session": d.goal.origin_session,
                            "parent_goal_id": d.goal.parent_goal_id,
                            "parent_task_id": d.goal.parent_task_id,
                            "root_goal_id": d.goal.root_goal_id,
                            "depth": d.goal.depth,
                            "workspace_path": d.goal.workspace_path,
                            "done_tasks": done_count,
                            "total_tasks": d.tasks.len(),
                            "attention_tasks": attention,
                            "updated_at": d.goal.updated_at,
                        })
                    })
                    .collect();
                json_result(json!({ "goals": compact }))
            }
            GoalOperationParam::Report => {
                let caller = goal_caller_from_mcp_ctx(&self.state, &ctx)?;
                let task_id = params
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ErrorData::invalid_params("report requires task_id", None))?;
                if let Some(expected) = params.goal_id.as_deref().map(str::trim) {
                    let owner = match self
                        .state
                        .store
                        .get_goal_task(crate::goal::local_task_id(task_id))
                        .map_err(map_flock_err)?
                    {
                        Some(task) => Some(task.goal_id),
                        None => self
                            .state
                            .store
                            .get_federation_inbound_task(task_id)
                            .map_err(map_flock_err)?
                            .map(|t| t.origin_goal_id),
                    };
                    if owner.as_deref() != Some(expected) {
                        return Err(ErrorData::invalid_params(
                            "task_id does not belong to goal_id",
                            None,
                        ));
                    }
                }
                let status = params
                    .status
                    .ok_or_else(|| ErrorData::invalid_params("report requires status", None))?
                    .into_task_status();
                let req = GoalTaskReportRequest {
                    handoff: params.handoff,
                    status,
                    summary: params.summary,
                    question: params.question,
                    session_id: params.from_session,
                    from_peer: Some(caller.as_str().to_string()),
                };
                let detail = crate::goal::handle_task_report(&self.state, &caller, task_id, req)
                    .await
                    .map_err(map_flock_err)?;
                let done_count = detail
                    .tasks
                    .iter()
                    .filter(|t| t.status == GoalTaskStatus::Done)
                    .count();
                let reported_task = detail.tasks.iter().find(|t| t.id == task_id || t.id == crate::goal::local_task_id(task_id));
                json_result(json!({
                    "ok": true,
                    "goal": {
                        "id": detail.goal.id,
                        "title": detail.goal.title,
                        "status": detail.goal.status,
                        "room_id": detail.goal.room_id,
                    },
                    "task": reported_task.map(|t| json!({
                        "id": t.id,
                        "key": t.key,
                        "status": t.status,
                        "loop_phase": t.loop_state.as_ref().map(|r| r.phase),
                        "completion_source": t.completion_source,
                        "summary": t.summary,
                        "verify_output": t.verify_output,
                    })),
                    "done_tasks": done_count,
                    "total_tasks": detail.tasks.len(),
                }))
            }
            GoalOperationParam::Control => {
                let caller = goal_caller_from_mcp_ctx(&self.state, &ctx)?;
                let goal_id = params
                    .goal_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ErrorData::invalid_params("control requires goal_id", None))?;
                let action = params
                    .action
                    .ok_or_else(|| ErrorData::invalid_params("control requires action", None))?
                    .as_str()
                    .to_string();
                let req = GoalControlRequest {
                    action,
                    task_id: params.task_id,
                    text: params.text,
                    from_peer: Some(caller.as_str().to_string()),
                };
                let detail = crate::goal::handle_goal_control(&self.state, &caller, goal_id, req)
                    .await
                    .map_err(map_flock_err)?;
                json_result(serde_json::to_value(detail).unwrap_or(Value::Null))
            }
        }
    }

    #[tool(
        description = "Request human approval inside a Flock room and wait for a decision (approve/deny or timeout). Returns JSON with `id`, `status`, `decision`, `note`, `scope`, and `expired`."
    )]
    pub async fn flock_request_approval(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<RequestApprovalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let role = auth_role_from_ctx(&ctx);
        if role == AuthRole::Federation {
            return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                "flock_request_approval does not allow federation callers".into(),
            )));
        }
        let room_id = params.room_id.trim();
        let title = params.title.trim();
        let detail = params.detail.trim();
        if room_id.is_empty() || title.is_empty() {
            return Err(ErrorData::invalid_params(
                "room_id and title must be non-empty",
                None,
            ));
        }
        let kind = match params.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => RoomApprovalKind::Custom,
            Some(raw) => RoomApprovalKind::parse_str(raw).ok_or_else(|| {
                ErrorData::invalid_params(
                    format!("invalid kind '{raw}'; expected command|file_change|permissions|elicitation|custom"),
                    None,
                )
            })?,
        };
        let peer_id = caller_peer_from_ctx(&self.state, &ctx)?
            .or_else(|| {
                params
                    .from_peer
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|raw| resolve_peer_token(&self.state, raw))
            })
            .or_else(|| {
                let sid = params
                    .from_session
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                self.state
                    .store
                    .find_unique_peer_by_session(sid, Some(room_id))
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| "mcp".to_string());
        let session_id = params
            .from_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let timeout_secs = params
            .timeout_secs
            .unwrap_or(crate::approvals::DEFAULT_APPROVAL_TIMEOUT_SECS)
            .clamp(1, crate::approvals::MAX_APPROVAL_TIMEOUT_SECS);
        let approval = RoomApproval {
            id: format!("appr-{}", uuid::Uuid::new_v4()),
            room_id: room_id.to_string(),
            peer_id,
            session_id,
            source: RoomApprovalSource::Mcp,
            kind,
            title: title.to_string(),
            detail: detail.to_string(),
            payload_json: None,
            status: RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: now_unix_ms(),
            resolved_at: None,
        };
        let (stored, rx) = self
            .state
            .approval_broker
            .create_and_register(&self.state.store, &self.state.ui_tx, approval)
            .map_err(map_flock_err)?;
        let resolution = self
            .state
            .approval_broker
            .wait_for_resolution(
                &stored.id,
                rx,
                std::time::Duration::from_secs(timeout_secs),
                &self.state.store,
                &self.state.ui_tx,
            )
            .await;
        match resolution {
            Some(res) => json_result(json!({
                "id": stored.id,
                "room_id": stored.room_id,
                "status": res.decision.to_status().as_str(),
                "decision": res.decision.as_str(),
                "note": res.note,
                "scope": res.scope.as_str(),
                "expired": false,
            })),
            None => json_result(json!({
                "id": stored.id,
                "room_id": stored.room_id,
                "status": "expired",
                "decision": "deny",
                "note": "timed out",
                "scope": "once",
                "expired": true,
            })),
        }
    }

    #[tool(
        description = "Manage room schedules. Only admins can create, update, delete or run schedules. Use create with name, trigger, prompt and targets, list, or get/update/delete/run_now/runs with an id. Manual runs preserve the next scheduled time. Use limit for run history."
    )]
    pub async fn flock_schedule(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<FlockScheduleParams>,
    ) -> Result<CallToolResult, ErrorData> {
        match auth_role_from_ctx(&ctx) {
            AuthRole::Admin => {}
            AuthRole::Peer if matches!(params.operation.as_str(), "list" | "get" | "runs") => {}
            AuthRole::Peer => {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "Changing or running schedules requires admin privileges".into(),
                )));
            }
            AuthRole::Federation => {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "flock_schedule does not allow federation callers".into(),
                )));
            }
        }
        json_result(params.execute(&self.state).await.map_err(map_flock_err)?)
    }

    #[tool(
        description = "Manage local Git worktrees. Use create with repo_root and name, list with optional repo_root/room_id/goal_id filters, or status, merge and remove with an id or unique name. Preview garbage collection with gc and dry_run=true."
    )]
    pub async fn flock_worktree(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<FlockWorktreeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        match auth_role_from_ctx(&ctx) {
            AuthRole::Admin | AuthRole::Peer => {}
            AuthRole::Federation => {
                return Err(map_flock_err(flock_core::FlockError::PermissionDenied(
                    "flock_worktree does not allow federation callers".into(),
                )));
            }
        }
        let value = run_worktree(&self.state, params).await?;
        json_result(value)
    }

    #[tool(
        description = "Manage cross-machine workspace projections (isolated remote sandboxes with BLAKE3 content-addressed manifests, hard secret deny-list, backup-before-auto-apply, and storage GC): operation='preview' | 'seed' | 'status' | 'diff' | 'apply' | 'rollback' | 'storage' | 'cleanup'. Note: preview/seed/apply/rollback/cleanup require admin caller."
    )]
    async fn flock_workspace(
        &self,
        Parameters(params): Parameters<WorkspaceParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        match params.operation {
            WorkspaceOperationParam::Preview => {
                require_admin(auth_role_from_ctx(&ctx))?;
                let ws = params
                    .workspace_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("preview requires workspace_path", None)
                    })?;
                let res = crate::workspace_sync::preview_local_workspace(
                    &self.state,
                    ws,
                    params.projection_id.as_deref(),
                )
                .await
                .map_err(map_flock_err)?;
                json_result(serde_json::to_value(res).unwrap_or(Value::Null))
            }
            WorkspaceOperationParam::Seed => {
                require_admin(auth_role_from_ctx(&ctx))?;
                let ws = params
                    .workspace_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("seed requires workspace_path", None)
                    })?;
                let hub_id = params
                    .peer_hub_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ErrorData::invalid_params("seed requires peer_hub_id", None))?;
                let req = crate::workspace_sync::SeedProjectionRequest {
                    workspace_path: ws.to_string(),
                    peer_hub_id: hub_id.to_string(),
                    projection_id: params.projection_id,
                    confirmed: params.confirmed.unwrap_or(false),
                    init_git_baseline: params.init_git_baseline.unwrap_or(true),
                };
                let res = crate::workspace_sync::seed_projection_to_remote(&self.state, req)
                    .await
                    .map_err(map_flock_err)?;
                json_result(res)
            }
            WorkspaceOperationParam::Status => {
                if let Some(pid) = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let rec = self
                        .state
                        .store
                        .get_workspace_projection(pid)
                        .map_err(map_flock_err)?
                        .ok_or_else(|| {
                            ErrorData::invalid_params(format!("unknown projection '{pid}'"), None)
                        })?;
                    let summary = flock_core::WorkspaceProjectionSummary::from(&rec);
                    json_result(serde_json::to_value(summary).unwrap_or(Value::Null))
                } else {
                    let list: Vec<flock_core::WorkspaceProjectionSummary> = self
                        .state
                        .store
                        .list_workspace_projections()
                        .map_err(map_flock_err)?
                        .iter()
                        .map(flock_core::WorkspaceProjectionSummary::from)
                        .collect();
                    json_result(serde_json::to_value(list).unwrap_or(Value::Null))
                }
            }
            WorkspaceOperationParam::Diff => {
                let pid = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("diff requires projection_id", None)
                    })?;
                if params.refresh.unwrap_or(true) {
                    let _ = crate::workspace_sync::pull_candidate_for_projection(&self.state, pid)
                        .await
                        .map_err(map_flock_err)?;
                }
                let res = crate::workspace_sync::compute_origin_apply_preview(&self.state, pid)
                    .map_err(map_flock_err)?;
                json_result(serde_json::to_value(res).unwrap_or(Value::Null))
            }
            WorkspaceOperationParam::Apply => {
                require_admin(auth_role_from_ctx(&ctx))?;
                let pid = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("apply requires projection_id", None)
                    })?;
                let res =
                    crate::workspace_sync::apply_origin_candidate_and_promote(&self.state, pid)
                        .await
                        .map_err(map_flock_err)?;
                json_result(serde_json::to_value(res).unwrap_or(Value::Null))
            }
            WorkspaceOperationParam::Rollback => {
                require_admin(auth_role_from_ctx(&ctx))?;
                let pid = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("rollback requires projection_id", None)
                    })?;
                let res = crate::workspace_sync::rollback_origin_projection(&self.state, pid)
                    .map_err(map_flock_err)?;
                json_result(res)
            }
            WorkspaceOperationParam::Storage => {
                let summary = crate::workspace_sync::build_storage_summary(&self.state)
                    .map_err(map_flock_err)?;
                json_result(serde_json::to_value(summary).unwrap_or(Value::Null))
            }
            WorkspaceOperationParam::Cleanup => {
                require_admin(auth_role_from_ctx(&ctx))?;
                let res = if let Some(pid) = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    crate::workspace_sync::delete_projection_and_gc(&self.state, pid)
                        .map_err(map_flock_err)?
                } else {
                    crate::workspace_sync::run_projection_gc(&self.state).map_err(map_flock_err)?
                };
                json_result(serde_json::to_value(res).unwrap_or(Value::Null))
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceOperationParam {
    Preview,
    Seed,
    Status,
    Diff,
    Apply,
    Rollback,
    Storage,
    Cleanup,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceParams {
    /// Operation: "preview", "seed", "status", "diff", "apply", "rollback", "storage", or "cleanup".
    pub operation: WorkspaceOperationParam,
    /// Local workspace path (required for "preview" and "seed").
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Remote hub ID, peer prefix, or remote_node_id (required for "seed").
    #[serde(default)]
    pub peer_hub_id: Option<String>,
    /// Projection ID (optional for "preview"/"seed"/"status"/"cleanup"; required for "diff"/"apply"/"rollback").
    #[serde(default)]
    pub projection_id: Option<String>,
    /// Explicit confirmation for initial seed or when secret-scan warnings exist.
    #[serde(default)]
    pub confirmed: Option<bool>,
    /// Initialize synthetic `.git` baseline inside the remote sandbox (default true).
    #[serde(default)]
    pub init_git_baseline: Option<bool>,
    /// Pull latest candidate from remote worker before computing diff (default true).
    #[serde(default)]
    pub refresh: Option<bool>,
}

fn compact_goal_detail_json(detail: &flock_core::GoalDetail) -> Value {
    let tasks: Vec<Value> = detail
        .tasks
        .iter()
        .map(|t| {
            let value = json!({
                "id": t.id,
                "key": t.key,
                "title": t.title,
                "assignee_peer": t.assignee_peer,
                "status": t.status,
                "completion_source": t.completion_source,
                "approved_by": t.approved_by,
                "blocked_by": t.blocked_by,
                "projection": t.projection,
                "lock_key": t.lock_key,
                "blocked_by_lock_holder": t.blocked_by_lock_holder,
                "summary": t.summary,
                "question": t.question,
                "worker_session_id": t.worker_session_id,
                "lease_expires_at": t.lease_expires_at,
                "updated_at": t.updated_at,
            });
            crate::inbox::with_loop_progress(value, t)
        })
        .collect();
    json!({
        "goal": detail.goal,
        "tasks": tasks,
        "recent_events_count": detail.recent_events.len(),
    })
}

const MCP_INSTRUCTIONS: &str = "Flock multi-harness communication hub & unified MCP gateway. Use flock_roster (check inbound_mode: push_gui | push_cli | pull_inbox), flock_list_sessions, flock_send, flock_wait_inbox (goal_id, room_id + after_message_id, or Antigravity session_id, includes status_snapshot on timeout), flock_room_history, flock_room_summary, flock_report_status, and flock_request_approval. Start a new session with flock_memory(action='context', workspace='<full path or configured Vault partition>'). Search published local rules with flock_memory(action='index', mode='vault', query='...', workspace='<path or partition>'). Use mode='combined' with an exact absolute workspace for separate history evidence. Use claude-mem style progressive retrieval with flock_memory actions or flock_sessiongraph operations: L1 index/recall (sessionId + startSeq/endSeq) → L2 timeline → L3 details/session (session_id, around_seq or start_seq/end_seq, fold_tools=true, max_chars) → L4 evidence/event with seq=eventSeq only for exact evidence. Use node=all explicitly to include remote machines. Manage local Markdown notes via vault_list, vault_save, vault_delete and vault_consolidate (preview with dry_run=true). Use flock_goal (create/get/report/control Goal DAGs), flock_schedule (create/list/get/update/delete/run_now/runs for room schedules), flock_worktree (create/list/status/merge/remove/gc local Git worktrees), flock_workspace (cross-machine projection preview/seed/status/diff/apply/rollback/storage/cleanup), and flock_mcp_list / flock_mcp_schema / flock_mcp_call for managed tools.";

#[tool_handler]
impl rmcp::ServerHandler for FlockMcpServer {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new("flock", env!("CARGO_PKG_VERSION")))
        .with_instructions(MCP_INSTRUCTIONS)
    }

    async fn on_initialized(&self, context: rmcp::service::NotificationContext<RoleServer>) {
        self.subscribe_tools(context.peer);
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, ErrorData> {
        let modules = &self.state.modules;
        let worktree_enabled = modules.is_module_discoverable(ModuleId::Worktree).await;
        let memory_enabled = modules.is_module_discoverable(ModuleId::Memory).await;
        let tools = Self::tool_router()
            .list_all()
            .into_iter()
            .filter(|tool| match tool.name.as_ref() {
                "flock_worktree" => worktree_enabled,
                "flock_memory" => memory_enabled,
                _ => true,
            })
            .collect();
        let supports_cache_hints = context
            .protocol_version()
            .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28);
        Ok(rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms: supports_cache_hints.then_some(0),
            cache_scope: supports_cache_hints.then_some(rmcp::model::CacheScope::Public),
        })
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let started = std::time::Instant::now();
        let timestamp_ms = now_unix_ms();
        let tool_name = request.name.to_string();
        // Reject malformed transport identities before dispatch or command-log side effects.
        let caller_peer = caller_peer_from_ctx(&self.state, &context)?;
        // Keep the audit record without copying private notes or retrieved context into logs.
        let memory_call = tool_name == "flock_memory";
        let args_json = request
            .arguments
            .as_ref()
            .and_then(|args| {
                if memory_call {
                    let action = args.get("action")?.as_str()?;
                    MEMORY_ACTIONS
                        .contains(&action)
                        .then(|| json!({"action":action}).to_string())
                } else {
                    serde_json::to_string(args).ok()
                }
            })
            .unwrap_or_default();

        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let router = Self::tool_router();
        // ToolRouter::call turns decoding failures into isError text. Use
        // the enabled route's typed error before rmcp drops its error code.
        let res = if tool_name == "flock_sessiongraph" && router.has_route(&tool_name) {
            (router.map[tool_name.as_str()].call)(tcc)
                .await
                .map_err(|err| {
                    if err.code == ErrorCode::INVALID_PARAMS && err.data.is_none() {
                        sg_invalid(err.message)
                    } else {
                        err
                    }
                })
        } else {
            router.call(tcc).await
        };

        let (ok, exit_code, mut output, mut error) = extract_mcp_tool_outcome(&res);
        if memory_call {
            output.clear();
            error = error.map(|_| "flock_memory request failed".to_owned());
        }
        let source = caller_peer
            .map(|p| format!("mcp:{p}"))
            .unwrap_or_else(|| "mcp".to_string());
        let command_line = if args_json.is_empty() || args_json == "{}" {
            format!("mcp {tool_name}")
        } else {
            format!("mcp {tool_name} {args_json}")
        };
        let mut argv = vec!["mcp".to_string(), tool_name.clone()];
        if !args_json.is_empty() && args_json != "{}" {
            argv.push(args_json);
        }

        self.state.record_command_log(CommandLogEntry {
            seq: 0,
            id: format!("mcp-{}", uuid::Uuid::new_v4()),
            timestamp_ms,
            command: tool_name,
            argv,
            command_line,
            cwd: None,
            source,
            pid: std::process::id(),
            exit_code,
            ok,
            duration_ms: started.elapsed().as_millis() as u64,
            output: truncate_utf8_bytes(&output, COMMAND_LOG_MAX_OUTPUT_BYTES),
            error: error.map(|e| truncate_utf8_bytes(&e, COMMAND_LOG_MAX_OUTPUT_BYTES)),
        });

        res
    }
}

fn extract_mcp_tool_outcome(
    res: &Result<rmcp::model::CallToolResponse, ErrorData>,
) -> (bool, i32, String, Option<String>) {
    match res {
        Ok(rmcp::model::CallToolResponse::Complete(result)) => {
            let text = result
                .content
                .iter()
                .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            let body = if !text.is_empty() {
                text
            } else if result.content.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&result.content).unwrap_or_default()
            };
            if result.is_error.unwrap_or(false) {
                (false, 1, String::new(), Some(body))
            } else {
                (true, 0, body, None)
            }
        }
        Ok(rmcp::model::CallToolResponse::InputRequired(_)) => {
            (true, 0, "[input_required]".to_string(), None)
        }
        Ok(rmcp::model::CallToolResponse::Task(task)) => (
            true,
            0,
            serde_json::to_string(task).unwrap_or_default(),
            None,
        ),
        Ok(_) => (true, 0, String::new(), None),
        Err(err) => (false, 1, String::new(), Some(err.message.to_string())),
    }
}

fn format_wait_messages(state: &HubState, messages: &[flock_core::ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            json!({
                "room_id": m.room_id,
                "channel_id": state.store.message_channel_id(&m.room_id, &m.id).ok().flatten(),
                "message_id": m.id,
                "from_peer": m.from_peer,
                "from_session": m.from_session,
                "content": m.content,
                "reply_to": m.reply_to,
                "created_at": m.created_at,
            })
        })
        .collect()
}

async fn resolve_latest_antigravity_session(
    state: &HubState,
    adapter: &crate::state::AntigravityRuntimeAdapter,
) -> Option<String> {
    #[cfg(not(feature = "bundled-adapters"))]
    if let Some(id) = adapter.latest().await { return Some(id); }
    #[cfg(feature = "bundled-adapters")]
    {
    let mut live = adapter.registry().all_live_sessions().await;
    if !live.is_empty() {
        live.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        return Some(live.remove(0).session_id);
    }
    if let Some(entry) = adapter.registry().any_ls_entry().await {
        return Some(entry.conversation_id);
    }
    }
    if let Ok(mut stored) = state.store.list_sessions(Some("antigravity"))
        && !stored.is_empty()
    {
        stored.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        if let Some(active) = stored.iter().find(|s| s.run_state != RunState::Offline) {
            return Some(active.session_id.clone());
        }
        return Some(stored.remove(0).session_id);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::ServerHandler;

    #[tokio::test]
    async fn compact_goal_includes_loop_progress_without_worker_context() {
        let state = crate::HubState::new(flock_store::FlockStore::open_in_memory().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let request = serde_json::from_value(json!({
            "title":"test", "description":"check", "workspace_path":dir.path(),
            "tasks":[{"key":"step","assignee_peer":"codex","instruction":"inspect",
                      "loop":{"enabled":true,"max_rounds":4}}]
        })).unwrap();
        let detail = crate::goal::validate_and_create_goal(
            &state, &crate::goal::CallerIdentity::Human, request
        ).await.unwrap();
        let compact = compact_goal_detail_json(&detail);
        let progress = &compact["tasks"][0]["loop"];
        assert_eq!(progress["max_rounds"], 4);
        assert_eq!(progress["completed_rounds"], 0);
        assert!(progress.get("trajectory").is_none());
        assert!(progress.get("handoff").is_none());
    }

    #[test]
    fn sessiongraph_params_forwards_all_v5_fields_to_query() {
        let params: SessionGraphParams = serde_json::from_value(json!({
            "operation": "session",
            "mode": "cards",
            "query": "hybrid recall",
            "session_id": "sess-123",
            "around_seq": 42,
            "start_seq": 10,
            "end_seq": 80,
            "window_turns": 6,
            "fold_tools": false,
            "max_chars": 4096,
            "limit": 5,
            "offset": 2,
            "seq": 43,
            "window_before": 1,
            "window_after": 3,
            "depth": 4,
            "workspace": "/ws/demo",
            "source": "antigravity",
            "after": 1000,
            "before": 2000,
            "kinds": ["user", "assistant"],
            "dedupe_by_session": true,
            "max_snippet_chars": 180,
            "force": true,
            "node": "local"
        }))
        .expect("deserialize SessionGraphParams");

        assert_eq!(params.node.as_deref(), Some("local"));
        let q = params.into_query();
        assert_eq!(q.operation.as_deref(), Some("session"));
        assert_eq!(q.mode.as_deref(), Some("cards"));
        assert_eq!(q.query.as_deref(), Some("hybrid recall"));
        assert_eq!(q.session_id.as_deref(), Some("sess-123"));
        assert_eq!(q.around_seq, Some(42));
        assert_eq!(q.start_seq, Some(10));
        assert_eq!(q.end_seq, Some(80));
        assert_eq!(q.window_turns, Some(6));
        assert_eq!(q.fold_tools, Some(false));
        assert_eq!(q.max_chars, Some(4096));
        assert_eq!(q.limit, Some(5));
        assert_eq!(q.offset, Some(2));
        assert_eq!(q.seq, Some(43));
        assert_eq!(q.window_before, Some(1));
        assert_eq!(q.window_after, Some(3));
        assert_eq!(q.depth, Some(4));
        assert_eq!(q.workspace.as_deref(), Some("/ws/demo"));
        assert_eq!(q.source.as_deref(), Some("antigravity"));
        assert_eq!(q.since, Some(1000));
        assert_eq!(q.until, Some(2000));
        assert_eq!(
            q.kinds,
            Some(vec!["user".to_string(), "assistant".to_string()])
        );
        assert_eq!(q.dedupe_by_session, Some(true));
        assert_eq!(q.max_snippet_chars, Some(180));
        assert_eq!(q.force, Some(true));
    }

    #[test]
    fn mcp_tool_schema_and_instructions_expose_recall_and_four_tier_workflow() {
        let tool = FlockMcpServer::tool_router()
            .get("flock_sessiongraph")
            .expect("flock_sessiongraph tool registered")
            .clone();

        let desc = tool.description.as_deref().unwrap_or("");
        for needle in [
            "recall",
            "session_id",
            "startSeq",
            "endSeq",
            "around_seq",
            "fold_tools=true",
            "max_chars",
            "event",
            "seq=eventSeq",
        ] {
            assert!(
                desc.contains(needle),
                "tool description should mention '{needle}': {desc}"
            );
        }

        let props = tool
            .input_schema
            .get("properties")
            .and_then(|v| v.as_object())
            .expect("input_schema properties");
        for field in [
            "mode",
            "around_seq",
            "start_seq",
            "end_seq",
            "window_turns",
            "fold_tools",
            "max_chars",
            "has_errors",
            "file",
            "before_seq",
        ] {
            assert!(
                props.contains_key(field),
                "JSON schema missing '{field}' property"
            );
            let field_desc = props[field]
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            assert!(
                !field_desc.is_empty(),
                "JSON schema property '{field}' should have a doc description"
            );
        }
        let kinds_desc = props["kinds"]
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(
            kinds_desc.contains("tool_result"),
            "kinds doc description should mention 'tool_result': {kinds_desc}"
        );

        let v6_camel: SessionGraphParams = serde_json::from_value(json!({
            "operation": "recall",
            "query": "panic",
            "hasErrors": true,
            "file": "crates/flock-hub/src/routes.rs",
            "beforeSeq": 42
        }))
        .expect("deserialize camelCase v6 SessionGraphParams");
        assert_eq!(v6_camel.has_errors, Some(true));
        assert_eq!(
            v6_camel.file.as_deref(),
            Some("crates/flock-hub/src/routes.rs")
        );
        assert_eq!(v6_camel.before_seq, Some(42));

        let v6_snake: SessionGraphParams = serde_json::from_value(json!({
            "operation": "session",
            "session_id": "s-1",
            "has_errors": false,
            "file": "main.rs",
            "before_seq": 10
        }))
        .expect("deserialize snake_case v6 SessionGraphParams");
        assert_eq!(v6_snake.has_errors, Some(false));
        assert_eq!(v6_snake.file.as_deref(), Some("main.rs"));
        assert_eq!(v6_snake.before_seq, Some(10));

        let store = flock_store::FlockStore::open_in_memory().expect("open in-memory flock store");
        let state = HubState::new(store);
        let server = FlockMcpServer::new(state);
        let info = server.get_info();
        assert_eq!(
            info.capabilities
                .tools
                .as_ref()
                .and_then(|t| t.list_changed),
            Some(true)
        );
        let instructions = info.instructions.as_deref().unwrap_or("");
        for needle in [
            "flock_memory",
            "claude-mem",
            "L1 index/recall",
            "L2 timeline",
            "L3 details/session",
            "L4 evidence/event",
            "recall",
            "startSeq",
            "endSeq",
            "around_seq",
            "fold_tools=true",
            "max_chars",
            "seq=eventSeq",
        ] {
            assert!(
                instructions.contains(needle),
                "server instructions should mention '{needle}': {instructions}"
            );
        }
    }

    #[test]
    fn worktree_schema_and_instructions_expose_all_operations() {
        let router = FlockMcpServer::tool_router();
        let tool = router
            .get("flock_worktree")
            .expect("worktree tool registered");
        let schema = json!(tool.input_schema);
        assert_eq!(schema["required"], json!(["operation"]));
        for field in [
            "operation",
            "id",
            "repo_root",
            "name",
            "branch",
            "base_ref",
            "into_branch",
            "path",
            "sparse_paths",
            "artifact_mode",
            "no_artifacts",
            "ff_only",
            "force",
            "keep_branch",
            "dry_run",
            "ttl_secs",
            "merged_only",
            "room_id",
            "goal_id",
            "session_id",
        ] {
            assert!(schema["properties"][field].is_object(), "{field}");
        }
        let operations = ["create", "list", "status", "remove", "gc", "merge"];
        assert_eq!(schema["properties"]["operation"]["enum"], json!(operations));
        assert_eq!(
            schema["properties"]["artifact_mode"]["enum"],
            json!(["cow", "symlink", "shared", "skip", null])
        );
        for op in operations {
            assert!(tool.description.as_deref().unwrap().contains(op), "{op}");
        }
        let server = worktree_server();
        assert!(
            server
                .get_info()
                .instructions
                .unwrap()
                .contains("flock_worktree")
        );
    }

    fn worktree_server() -> FlockMcpServer {
        FlockMcpServer::new(HubState::new(FlockStore::open_in_memory().unwrap()))
    }

    async fn worktree(server: &FlockMcpServer, args: Value) -> Result<Value, ErrorData> {
        let request = rmcp::model::CallToolRequestParams::new("flock_worktree")
            .with_arguments(args.as_object().unwrap().clone());
        let response = server
            .call_tool(request, test_context(server).await)
            .await?;
        let rmcp::model::CallToolResponse::Complete(result) = response else {
            panic!("expected a complete worktree response");
        };
        Ok(serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap())
    }

    #[tokio::test]
    async fn worktree_rejects_invalid_requests() {
        let server = worktree_server();
        for (args, field) in [
            (json!({"operation":"unknown"}), "operation"),
            (json!({"operation":"create","name":"one"}), "repo_root"),
            (
                json!({"operation":"create","name":"one","repo_root":" "}),
                "repo_root",
            ),
            (json!({"operation":"create","repo_root":"."}), "name"),
            (
                json!({"operation":"create","repo_root":".","name":" "}),
                "name",
            ),
            (
                json!({"operation":"create","repo_root":".","name":"one","artifact_mode":"copy"}),
                "artifact_mode",
            ),
            (
                json!({"operation":"create","repo_root":".","name":"one","artifact_mode":"  "}),
                "artifact_mode",
            ),
            (json!({"operation":"status"}), "id"),
            (json!({"operation":"remove","id":" "}), "id"),
            (json!({"operation":"merge"}), "id"),
            (json!({"operation":"gc","repo_root":" "}), "repo_root"),
        ] {
            let err = worktree(&server, args.clone()).await.unwrap_err();
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS, "{args}");
            assert!(err.message.contains(field), "{args}: {err}");
            assert_eq!(err.data.unwrap()["code"], "invalid_request");
        }
        let err = worktree(&server, json!({"operation":" StAtUs ","id":"unknown"}))
            .await
            .unwrap_err();
        assert_module_required(err, "worktree");
    }

    #[tokio::test]
    async fn mcp_gateway_requires_peer_identity_and_rejects_federation() {
        let server = worktree_server();
        let base = test_context(&server).await;
        let contexts = [
            base.clone(),
            context_with_request(&base, Some(AuthRole::Peer), None),
        ];

        for ctx in contexts {
            assert_permission_denied(
                server
                    .flock_mcp_list(
                        ctx.clone(),
                        Parameters(McpListParams {
                            server: None,
                            query: None,
                        }),
                    )
                    .await
                    .unwrap_err(),
            );
            assert_permission_denied(
                server
                    .flock_mcp_schema(
                        ctx.clone(),
                        Parameters(McpSchemaParams {
                            server: "missing".into(),
                            tool: "missing".into(),
                        }),
                    )
                    .await
                    .unwrap_err(),
            );
            assert_permission_denied(
                server
                    .flock_mcp_call(
                        ctx,
                        Parameters(McpCallParams {
                            server: "missing".into(),
                            tool: "missing".into(),
                            arguments: None,
                        }),
                    )
                    .await
                    .unwrap_err(),
            );
        }

        let federation = context_with_request(&base, Some(AuthRole::Federation), Some("dsh"));
        assert_permission_denied(
            server
                .flock_mcp_list(
                    federation.clone(),
                    Parameters(McpListParams {
                        server: None,
                        query: None,
                    }),
                )
                .await
                .unwrap_err(),
        );
        assert_permission_denied(
            server
                .flock_mcp_schema(
                    federation.clone(),
                    Parameters(McpSchemaParams {
                        server: "missing".into(),
                        tool: "missing".into(),
                    }),
                )
                .await
                .unwrap_err(),
        );
        assert_permission_denied(
            server
                .flock_mcp_call(
                    federation,
                    Parameters(McpCallParams {
                        server: "missing".into(),
                        tool: "missing".into(),
                        arguments: None,
                    }),
                )
                .await
                .unwrap_err(),
        );
    }

    #[tokio::test]
    async fn schedule_mutations_require_an_admin_on_each_request() {
        let server = worktree_server();
        let base = test_context(&server).await;
        for role in [None, Some(AuthRole::Peer), Some(AuthRole::Federation)] {
            for operation in ["create", "update", "delete", "run_now"] {
                let params = serde_json::from_value(json!({"operation":operation})).unwrap();
                let ctx = context_with_request(&base, role, None);
                let err = server.flock_schedule(ctx, Parameters(params)).await.unwrap_err();
                assert_permission_denied(err);
            }
        }
    }

    #[tokio::test]
    async fn worktree_allows_admin_and_peer_but_rejects_federation() {
        let server = worktree_server();
        let base = test_context(&server).await;
        for role in [AuthRole::Admin, AuthRole::Peer] {
            let err = server
                .flock_worktree(
                    context_with_request(&base, Some(role), None),
                    Parameters(serde_json::from_value(json!({"operation":"list"})).unwrap()),
                )
                .await
                .unwrap_err();
            assert_eq!(err.data.unwrap()["code"], "module_required");
        }

        assert_permission_denied(
            server
                .flock_worktree(
                    context_with_request(&base, Some(AuthRole::Federation), Some("dsh")),
                    Parameters(serde_json::from_value(json!({"operation":"list"})).unwrap()),
                )
                .await
                .unwrap_err(),
        );
    }

    #[tokio::test]
    async fn workspace_mutations_require_admin_even_with_peer_identity_hints() {
        let server = worktree_server();
        let base = test_context(&server).await;
        let operations = ["preview", "seed", "apply", "rollback", "cleanup"];

        for peer in [None, Some("human")] {
            for operation in operations {
                let params: WorkspaceParams =
                    serde_json::from_value(json!({"operation": operation})).unwrap();
                assert_permission_denied(
                    server
                        .flock_workspace(
                            Parameters(params),
                            context_with_request(&base, Some(AuthRole::Peer), peer),
                        )
                        .await
                        .unwrap_err(),
                );
            }
        }

        for operation in operations {
            let params: WorkspaceParams =
                serde_json::from_value(json!({"operation": operation})).unwrap();
            assert_permission_denied(
                server
                    .flock_workspace(
                        Parameters(params),
                        context_with_request(&base, Some(AuthRole::Federation), Some("dsh")),
                    )
                    .await
                    .unwrap_err(),
            );
        }
    }

    fn worktree_git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .args([
                "-c",
                "user.name=Flock Test",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn worktree_repo_fixture(dir: &Path, name: &str) -> std::path::PathBuf {
        let root = dir.join(name);
        fs::create_dir(&root).unwrap();
        worktree_git(&root, &["init", "-b", "main"]);
        fs::write(root.join("tracked"), "base").unwrap();
        worktree_git(&root, &["add", "tracked"]);
        worktree_git(&root, &["commit", "-m", "base"]);
        root
    }

    #[cfg(unix)]
    async fn mock_git_worktree_server(home: &Path) -> FlockMcpServer {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = home.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let mock_bin = bin_dir.join(ModuleId::Worktree.binary_filename());
        let py = r#"#!/usr/bin/env python3
import http.server, json, os, subprocess, sys, threading, time
if "--version" in sys.argv:
    print("flock-worktree 0.4.0-beta.7")
    sys.exit(0)
token = sys.argv[sys.argv.index("--token") + 1]
base_refs = {}
def git(cwd, *args):
    env = {k: v for k, v in os.environ.items() if k not in ("GIT_DIR","GIT_WORK_TREE","GIT_COMMON_DIR","GIT_INDEX_FILE","GIT_PREFIX")}
    env["GIT_TERMINAL_PROMPT"] = "0"
    return subprocess.run(["git", *args], cwd=cwd, env=env, text=True, capture_output=True)
class H(http.server.BaseHTTPRequestHandler):
    def _auth(self):
        return self.headers.get("Authorization") == f"Bearer {token}"
    def _reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if not self._auth():
            return self._reply(401, {"error": "unauthorized", "kind": "unauthorized"})
        if self.path == "/health":
            return self._reply(200, {"ok": True, "module": "worktree", "version": "0.4.0-beta.7"})
        self._reply(404, {"error": "not found", "kind": "not_found"})
    def do_POST(self):
        if not self._auth():
            return self._reply(401, {"error": "unauthorized", "kind": "unauthorized"})
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        if self.path == "/worktrees/create":
            repo = os.path.realpath(body["repo_root"])
            name = body["name"]
            branch = body.get("branch") or f"flock/{name}"
            base_ref = body.get("base_ref") or git(repo, "branch", "--show-current").stdout.strip() or "HEAD"
            wt_path = os.path.realpath(body["path"]) if body.get("path") else os.path.join(os.path.dirname(repo), f".wt-{os.path.basename(repo)}-{name}")
            r = git(repo, "worktree", "add", "-b", branch, wt_path, base_ref)
            if r.returncode != 0:
                return self._reply(400, {"error": r.stderr.strip(), "kind": "git"})
            base_refs[wt_path] = (repo, branch, base_ref)
            return self._reply(200, {
                "repo_root": repo, "name": name, "path": wt_path, "branch": branch,
                "base_ref": base_ref, "cow_backend": "fallback_copy", "sparse_paths": [],
                "artifacts": [], "disk": {"logical_bytes": 4, "physical_bytes": 4096, "estimated_saved_bytes": 0},
                "created_at": int(time.time()), "ttl_secs": body.get("ttl_secs"),
                "head_oid": git(wt_path, "rev-parse", "HEAD").stdout.strip(),
                "room_id": body.get("room_id"), "goal_id": body.get("goal_id"), "session_id": body.get("session_id"),
            })
        if self.path == "/worktrees/inspect":
            p = body["path"]
            base_ref = body.get("base_ref") or "main"
            if not os.path.exists(p):
                return self._reply(200, {"exists": False, "dirty": False, "current_branch": None, "head_oid": None, "is_merged": False, "disk": {"logical_bytes": 0, "physical_bytes": 0, "estimated_saved_bytes": 0}})
            dirty = bool(git(p, "status", "--porcelain").stdout.strip())
            br = git(p, "branch", "--show-current").stdout.strip() or None
            head = git(p, "rev-parse", "HEAD").stdout.strip() or None
            merged = git(p, "merge-base", "--is-ancestor", "HEAD", base_ref).returncode == 0
            total = sum(os.path.getsize(os.path.join(dp, f)) for dp, _, fs_ in os.walk(p) for f in fs_)
            return self._reply(200, {"exists": True, "dirty": dirty, "current_branch": br, "head_oid": head, "is_merged": merged, "disk": {"logical_bytes": total, "physical_bytes": 4096, "estimated_saved_bytes": 0}})
        if self.path == "/worktrees/merge":
            p = os.path.realpath(body["path"])
            target = body["target_branch"]
            repo, branch, _ = base_refs[p]
            args = ["merge", "--ff-only", branch] if body.get("strategy") == "ff" else ["merge", branch]
            r = git(repo, *args)
            if r.returncode != 0:
                return self._reply(400, {"error": r.stderr.strip(), "kind": "git"})
            head = git(repo, "rev-parse", "HEAD").stdout.strip()
            return self._reply(200, {"merged": True, "into_branch": target, "head_oid": head, "message": "merged"})
        if self.path == "/worktrees/remove":
            p = os.path.realpath(body["path"])
            force = bool(body.get("force"))
            keep_branch = bool(body.get("keep_branch"))
            repo, branch, base_ref = base_refs.get(p, (os.path.dirname(p), None, "main"))
            if not force:
                if git(p, "status", "--porcelain").stdout.strip():
                    return self._reply(400, {"error": f"worktree {p!r} is dirty", "kind": "dirty"})
                if not keep_branch and git(p, "merge-base", "--is-ancestor", "HEAD", base_ref).returncode != 0:
                    return self._reply(400, {"error": f"worktree {p!r} is unmerged", "kind": "unmerged"})
            rm_args = ["worktree", "remove"] + (["--force"] if force else []) + [p]
            r = git(repo, *rm_args)
            if r.returncode != 0:
                return self._reply(500, {"error": r.stderr.strip(), "kind": "git"})
            branch_deleted = False
            if branch and not keep_branch:
                bd = git(repo, "branch", "-D" if force else "-d", branch)
                branch_deleted = bd.returncode == 0
            return self._reply(200, {"removed": True, "path": p, "branch": branch, "branch_deleted": branch_deleted})
        self._reply(404, {"error": "unknown", "kind": "not_found"})
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({"type": "ready", "port": srv.server_address[1], "version": "0.4.0-beta.7"}), flush=True)
sys.stdin.read()
srv.shutdown()
"#;
        fs::write(&mock_bin, py).unwrap();
        fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = vault_test_state(home, &home.join("sg.db"));
        state
            .modules
            .enable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        FlockMcpServer::new(state)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_create_list_status_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let root = worktree_repo_fixture(dir.path(), "repo");
        let server = mock_git_worktree_server(&dir.path().join("flock")).await;
        let created = worktree(
            &server,
            json!({
                "operation": " CrEaTe ", "repo_root": format!(" {} ", root.display()),
                "name": " one ", "branch": " feature ", "base_ref": " ",
                "path": dir.path().join("checkout"), "artifact_mode": " SkIp ",
                "room_id": " room ", "goal_id": " goal ", "session_id": " session ", "ttl_secs": 60
            }),
        )
        .await
        .unwrap();
        let record = &created["record"];
        let id = &record["id"];
        assert!(id.as_str().unwrap().starts_with("wt-"));
        assert_eq!(record["repo_root"], json!(root.canonicalize().unwrap()));
        assert_eq!(record["name"], "one");
        assert_eq!(record["base_ref"], "main");
        assert_eq!(record["room_id"], "room");
        assert_eq!(record["goal_id"], "goal");
        assert_eq!(record["session_id"], "session");
        assert_eq!(record["ttl_secs"], 60);
        assert_eq!(created["current_branch"], "feature");
        assert_eq!(created["exists"], true);
        assert_eq!(created["dirty"], false);
        assert_eq!(created["is_merged"], true);
        assert!(created["disk"]["logical_bytes"].as_u64().unwrap() > 0);

        let list = worktree(
            &server,
            json!({
                "operation":"list","repo_root":root,"room_id":" room ","goal_id":" goal "
            }),
        )
        .await
        .unwrap();
        assert_eq!(list["worktrees"], json!([created]));
        for field in ["room_id", "goal_id", "repo_root"] {
            let empty = worktree(&server, json!({"operation":"list",(field):"different"}))
                .await
                .unwrap();
            assert_eq!(empty["worktrees"], json!([]));
        }
        let path = Path::new(record["path"].as_str().unwrap());
        fs::write(path.join("untracked"), "pending").unwrap();
        let status = worktree(&server, json!({"operation":"status","id":"one"}))
            .await
            .unwrap();
        assert_eq!(status["dirty"], true);
        assert_eq!(status["record"]["id"], *id);
        let err = worktree(&server, json!({"operation":"remove","id":id}))
            .await
            .unwrap_err();
        assert!(err.message.contains("uncommitted") && err.message.contains("--force"));
        assert_eq!(err.data.unwrap()["code"], "dirty");
        assert!(path.exists());
        let removed = worktree(&server, json!({"operation":"remove","id":id,"force":true}))
            .await
            .unwrap();
        assert_eq!(
            removed,
            json!({"removed":true,"id":id,"path":path,"branch":"feature","branch_deleted":true})
        );
        assert!(!path.exists());
        let err = worktree(&server, json!({"operation":"status","id":id}))
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "not_found");
        server.state.modules.shutdown_all(&server.state).await;
    }

    async fn create_test_worktree(
        server: &FlockMcpServer,
        root: &Path,
        name: &str,
        ttl: u64,
    ) -> Value {
        let mut created = worktree(
            server,
            json!({
                "operation":"create", "repo_root":root, "name":name, "ttl_secs":ttl,
                "no_artifacts":true
            }),
        )
        .await
        .unwrap();
        created["record"].take()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_ambiguous_name_requires_id_or_repo_root() {
        let dir = tempfile::tempdir().unwrap();
        let first = worktree_repo_fixture(dir.path(), "first");
        let second = worktree_repo_fixture(dir.path(), "second");
        let server = mock_git_worktree_server(&dir.path().join("flock")).await;
        let record = create_test_worktree(&server, &first, "shared", 0).await;
        let other = create_test_worktree(&server, &second, "shared", 0).await;

        let err = worktree(&server, json!({"operation":"status","id":"shared"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(err.data.unwrap()["code"], "invalid_request");
        assert!(err.message.to_ascii_lowercase().contains("ambiguous"));
        assert!(err.message.contains("repo_root") && err.message.contains("id"));

        let scoped = worktree(
            &server,
            json!({
                "operation":"status", "id":"shared", "repo_root":first
            }),
        )
        .await
        .unwrap();
        assert_eq!(scoped["record"], record);
        let by_id = worktree(
            &server,
            json!({
                "operation":"status", "id":other["id"]
            }),
        )
        .await
        .unwrap();
        assert_eq!(by_id["record"], other);
        server.state.modules.shutdown_all(&server.state).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_merge_and_unmerged_remove_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let root = worktree_repo_fixture(dir.path(), "repo");
        let server = mock_git_worktree_server(&dir.path().join("flock")).await;
        let record = create_test_worktree(&server, &root, "feature", 0).await;
        let checkout = Path::new(record["path"].as_str().unwrap());
        fs::write(checkout.join("tracked"), "new content").unwrap();
        worktree_git(checkout, &["commit", "-am", "feature"]);

        let err = worktree(&server, json!({"operation":"remove","id":record["id"]}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        assert!(err.message.contains("unmerged commits") && err.message.contains("--force"));
        assert_eq!(err.data.unwrap()["code"], "unmerged");
        assert!(checkout.exists());

        let before_merge = now_unix_ms();
        let response = worktree(
            &server,
            json!({
                "operation":"merge", "id":record["id"], "into_branch":"  ", "ff_only":true
            }),
        )
        .await
        .unwrap();
        let merged: WorktreeMergeResult = serde_json::from_value(response).unwrap();
        assert_eq!(record["id"], merged.id);
        assert!(merged.merged);
        assert_eq!(merged.into_branch, "main");
        assert_eq!(
            fs::read_to_string(root.join("tracked")).unwrap(),
            "new content"
        );
        let status = worktree(&server, json!({"operation":"status","id":record["id"]}))
            .await
            .unwrap();
        assert_eq!(status["head_oid"], merged.head_oid);
        assert_eq!(status["is_merged"], true);
        assert!(status["record"]["last_used_at"].as_i64().unwrap() >= before_merge);
        let removed = worktree(
            &server,
            json!({
                "operation":"remove","id":record["id"],"keep_branch":true
            }),
        )
        .await
        .unwrap();
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["branch_deleted"], false);
        assert!(!checkout.exists());
        worktree_git(&root, &["show-ref", "--verify", "refs/heads/flock/feature"]);
        server.state.modules.shutdown_all(&server.state).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_gc_dry_run_and_remove_skips_dirty_and_unmerged() {
        let dir = tempfile::tempdir().unwrap();
        let root = worktree_repo_fixture(dir.path(), "repo");
        let server = mock_git_worktree_server(&dir.path().join("flock")).await;
        let outside_server = mock_git_worktree_server(&dir.path().join("outside-flock")).await;
        let clean = create_test_worktree(&server, &root, "clean", 0).await;
        let outside = create_test_worktree(&outside_server, &root, "outside", 0).await;
        let merged = worktree(
            &server,
            json!({"operation":"gc","repo_root":root,"merged_only":true,"ttl_secs":86400,"dry_run":true}),
        )
        .await
        .unwrap();
        assert_eq!(merged["removed"], json!([]));
        assert_eq!(merged["skipped"][0]["id"], clean["id"]);
        assert_eq!(merged["skipped"][0]["reason"], "ttl not expired");

        let dirty = create_test_worktree(&server, &root, "dirty", 0).await;
        let ahead = create_test_worktree(&server, &root, "ahead", 86400).await;
        let other_root = worktree_repo_fixture(dir.path(), "elsewhere");
        let other = create_test_worktree(&server, &other_root, "other", 0).await;
        let path = |r: &Value| std::path::PathBuf::from(r["path"].as_str().unwrap());
        fs::write(path(&dirty).join("untracked"), "pending").unwrap();
        worktree_git(
            &path(&ahead),
            &["commit", "--allow-empty", "-m", "unmerged"],
        );
        let status = worktree(&server, json!({"operation":"status","id":"clean"}))
            .await
            .unwrap();

        for dry_run in [true, false] {
            let gc = worktree(
                &server,
                json!({
                    "operation":"gc", "repo_root":root, "dry_run":dry_run
                }),
            )
            .await
            .unwrap();
            assert_eq!(gc["dry_run"], dry_run);
            assert_eq!(gc["pruned_git_entries"], !dry_run);
            assert_eq!(gc["removed"], json!([clean["id"]]));
            if clean["cow_backend"] == "fallback_copy" {
                assert_eq!(
                    gc["freed_estimated_bytes"],
                    status["disk"]["physical_bytes"]
                );
            } else {
                assert_eq!(gc["freed_estimated_bytes"], 0);
            }
            let skipped = gc["skipped"].as_array().unwrap();
            assert_eq!(skipped.len(), 2);
            for (r, reason) in [(&dirty, "dirty"), (&ahead, "unmerged and not expired")] {
                assert!(
                    skipped.contains(&json!({"id":r["id"],"path":r["path"],"reason":reason})),
                    "{gc}"
                );
            }

            assert_eq!(path(&clean).exists(), dry_run);
            assert!(path(&outside).exists());
            let list = worktree(&server, json!({"operation":"list"}))
                .await
                .unwrap();
            let views = list["worktrees"].as_array().unwrap();
            assert_eq!(views.iter().any(|v| v["record"] == clean), dry_run);
            for r in [&dirty, &ahead, &other] {
                assert!(path(r).exists());
                assert!(views.iter().any(|v| &v["record"] == r));
            }
        }

        let preview = worktree(
            &server,
            json!({
                "operation":"gc", "repo_root":root, "ttl_secs":0, "dry_run":true
            }),
        )
        .await
        .unwrap();
        assert_eq!(preview["removed"], json!([ahead["id"]]));
        let merged_only = worktree(
            &server,
            json!({
                "operation":"gc", "repo_root":root, "ttl_secs":0, "merged_only":true, "dry_run":true
            }),
        )
        .await
        .unwrap();
        assert_eq!(merged_only["removed"], json!([]));
        assert!(
            merged_only["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == ahead["id"] && r["reason"] == "unmerged")
        );

        // Expiration removes the clean checkout, preserving unmerged commits.
        let live = worktree(
            &server,
            json!({"operation":"gc", "repo_root":root, "ttl_secs":0}),
        )
        .await
        .unwrap();
        assert_eq!(live["removed"], preview["removed"]);
        assert!(!path(&ahead).exists());
        worktree_git(&root, &["show-ref", "--verify", "refs/heads/flock/ahead"]);
        let missing = worktree(&server, json!({"operation":"status","id":ahead["id"]}))
            .await
            .unwrap_err();
        assert_eq!(missing.data.unwrap()["code"], "not_found");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_mcp_create_rolls_back_store_failure_and_honors_merged_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let root = worktree_repo_fixture(dir.path(), "repo");
        let server = mock_git_worktree_server(&dir.path().join("home")).await;
        let path = dir.path().join("failed");
        let failed = worktree(
            &server,
            json!({"operation":"create","repo_root":root,"path":path,
            "name":"overflow","ttl_secs":u64::MAX}),
        )
        .await
        .unwrap_err();
        assert_eq!(failed.data.unwrap()["code"], "invalid_request");
        assert!(!path.exists());
        worktree_git(&root, &["branch", "flock/overflow"]);
        let recent = create_test_worktree(&server, &root, "recent", 3600).await;
        let preview = worktree(
            &server,
            json!({"operation":"gc","merged_only":true,"dry_run":true}),
        )
        .await
        .unwrap();
        assert_eq!(preview["removed"], json!([]));
        assert_eq!(preview["skipped"][0]["id"], recent["id"]);
        assert_eq!(preview["skipped"][0]["reason"], "ttl not expired");
        server.state.modules.shutdown_all(&server.state).await;
    }

    fn schema_enum<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
        if let Some(reference) = schema["$ref"].as_str() {
            return schema_enum(
                root,
                root.pointer(reference.strip_prefix('#').unwrap()).unwrap(),
            );
        }
        if let Some(branches) = schema["anyOf"].as_array() {
            return schema_enum(root, branches.iter().find(|v| v["type"] != "null").unwrap());
        }
        assert!(schema["enum"].is_array(), "missing enum in {schema}");
        &schema["enum"]
    }

    #[test]
    fn tools_advertise_canonical_enums_limits_and_local_default() {
        let router = FlockMcpServer::tool_router();
        let sg_tool = router.get("flock_sessiongraph").unwrap();
        for op in SESSIONGRAPH_OPERATIONS {
            assert!(sg_tool.description.as_deref().unwrap().contains(op));
        }
        let sg = json!(sg_tool.input_schema);
        let props = &sg["properties"];
        for (field, values) in [
            ("operation", json!(SESSIONGRAPH_OPERATIONS)),
            ("source", json!(SESSIONGRAPH_SOURCES)),
        ] {
            assert_eq!(schema_enum(&sg, &props[field]), &values);
        }
        assert_eq!(
            schema_enum(&sg, &props["kinds"]["items"]),
            &json!(SESSIONGRAPH_KINDS)
        );
        assert_eq!(props["node"]["default"], "local");
        assert!(props["since"].is_object() && props["until"].is_object());
        for (field, min, max) in [
            ("limit", 1, 200),
            ("depth", 1, 64),
            ("window_before", 0, 20),
            ("window_after", 0, 20),
            ("window_turns", 0, 20),
            ("max_chars", 1, 200_000),
            ("max_snippet_chars", 1, 280),
        ] {
            assert_eq!(
                props[field]["minimum"].as_f64(),
                Some(min as f64),
                "{field}"
            );
            assert_eq!(
                props[field]["maximum"].as_f64(),
                Some(max as f64),
                "{field}"
            );
        }

        let memory = json!(router.get("flock_memory").unwrap().input_schema);
        let props = &memory["properties"];
        assert_eq!(memory["required"], json!(["action"]));
        assert_eq!(
            schema_enum(&memory, &props["action"]),
            &json!(MEMORY_ACTIONS)
        );
        assert_eq!(schema_enum(&memory, &props["scope"]), &json!(MEMORY_SCOPES));
        assert_eq!(schema_enum(&memory, &props["type"]), &json!(MEMORY_TYPES));
        assert_eq!(props["node"]["default"], "local");
        assert_eq!(props["max_tokens"]["minimum"].as_f64(), Some(2.0));
        assert_eq!(props["max_tokens"]["maximum"].as_f64(), Some(1000.0));
    }

    fn graph(input: Value) -> Result<SessionGraphParams, ErrorData> {
        let mut params: SessionGraphParams = serde_json::from_value(input).unwrap();
        params.normalize_and_validate(AuthRole::Admin)?;
        Ok(params)
    }

    #[test]
    fn rejects_invalid_sessiongraph_operations_filters_and_unbounded_reads() {
        for input in [
            json!({"operation": ""}),
            json!({"operation": "  "}),
            json!({"operation": "unknown"}),
            json!({"source": ""}),
            json!({"operation":"index", "force":true, "source":"  "}),
            json!({"operation":"index", "force":true, "source":"unknown"}),
            json!({"kinds":[]}),
            json!({"kinds":["title","message"]}),
            json!({"operation":"session"}),
            json!({"operation":"trace","session_id":" "}),
            json!({"operation":"event","seq":1}),
            json!({"operation":"event","session_id":"one"}),
            json!({"seq":-1}),
            json!({"since":2,"until":1}),
            json!({"limit":0}),
            json!({"limit":201}),
            json!({"depth":0}),
            json!({"depth":65}),
            json!({"max_chars":0}),
            json!({"maxChars":200001}),
            json!({"maxSnippetChars":0}),
            json!({"max_snippet_chars":281}),
            json!({"window_before":21}),
            json!({"windowAfter":21}),
            json!({"window_turns":21}),
        ] {
            let err = graph(input.clone()).expect_err("invalid request");
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS, "{input}");
            assert_eq!(err.data.unwrap()["code"], "SESSIONGRAPH_INVALID_REQUEST");
        }
        for input in [
            json!({"operation":null}),
            json!({"operation":"index","force":true,"source":null}),
            json!({"operation":"index","force":true,"sources":["unknown"]}),
            json!({"window_before":-1}),
        ] {
            assert!(serde_json::from_value::<SessionGraphParams>(input).is_err());
        }
        graph(
            json!({"limit":200,"max_chars":200000,"window_turns":0,"window_before":20,
            "window_after":0,"max_snippet_chars":280,"depth":64,"kinds":SESSIONGRAPH_KINDS}),
        )
        .unwrap();
    }

    #[test]
    fn aliases_are_canonical_before_dispatch_and_only_explicit_all_fans_out() {
        for (alias, source) in [
            ("codex", "chatgpt"),
            (" CC ", "claude"),
            ("codebuddy_cn", "codebuddy"),
            ("zc", "zcode"),
            ("qodercli", "qoder"),
            ("kimi-code", "kimi"),
            ("pi-code", "pi"),
            ("pi_code", "pi"),
            ("pi-agent", "pi"),
            ("pi_agent", "pi"),
            ("pi-coding-agent", "pi"),
            ("pi_coding_agent", "pi"),
            ("agy", "antigravity"),
        ] {
            let params = graph(json!({"operation":"index","source":alias,"force":true})).unwrap();
            assert_eq!(params.node.as_deref(), Some("local"));
            assert_eq!(params.into_query().source.as_deref(), Some(source));
        }
        for source in SESSIONGRAPH_SOURCES {
            assert_eq!(
                graph(json!({"source":source})).unwrap().source.as_deref(),
                Some(source)
            );
        }
        let params = graph(json!({"node":" ", "since":4, "until":5})).unwrap();
        assert_eq!(params.node.as_deref(), Some("local"));
        let q = params.into_query();
        assert_eq!(q.operation.as_deref(), Some("search"));
        assert_eq!((q.since, q.until), (Some(4), Some(5)));
        assert_eq!(
            graph(json!({"node":" all "})).unwrap().node.as_deref(),
            Some("all")
        );
    }

    #[test]
    fn sessiongraph_errors_keep_distinct_codes_and_retry_policy() {
        use SessionGraphError::*;
        for (error, rpc, category, status, retry) in [
            (
                InvalidRequest("bad query".into()),
                -32602,
                "invalid_request",
                400,
                false,
            ),
            (
                NotFound("no such event".into()),
                -32004,
                "not_found",
                404,
                false,
            ),
            (
                Io("permission denied by remote".into()),
                -32003,
                "permission_denied",
                403,
                false,
            ),
            (
                Io("federation RPC timed out".into()),
                -32008,
                "timeout",
                408,
                true,
            ),
            (
                Io("service unavailable".into()),
                -32009,
                "unavailable",
                503,
                true,
            ),
            (
                Corrupt("broken index".into()),
                -32603,
                "corrupt",
                500,
                false,
            ),
            (
                Io("missing permissions.md".into()),
                -32603,
                "io",
                500,
                false,
            ),
        ] {
            let err = map_sg_err(error);
            assert_eq!(err.code, ErrorCode(rpc));
            assert_eq!(
                err.data.unwrap(),
                json!({
                    "category":category, "http_status":status, "retryable":retry,
                    "code":format!("SESSIONGRAPH_{}", category.to_ascii_uppercase())
                })
            );
        }
    }

    #[test]
    fn page_hints_count_the_requested_collection_and_preserve_remote_errors() {
        for (op, key) in [
            ("search", "hits"),
            ("search", "cards"),
            ("recall", "cards"),
            ("timeline", "sessions"),
            ("touched", "files"),
            ("workspaces", "workspaces"),
        ] {
            let errors = json!([{"hubId":"one","error":"offline"},{"hubId":"two","error":"busy"}]);
            let mut page = json!({key:[{},{}],"remoteErrors":errors});
            if op == "timeline" {
                page["truncated"] = json!(true);
            } else {
                page["total"] = json!(8);
            }
            normalize_sessiongraph_response(&mut page, op, 4, None);
            assert_eq!(page["hasMore"], true, "{op}");
            assert_eq!(page["nextOffset"], 6);
            assert_eq!(page["truncated"], true);
            assert_eq!(page["candidateCapped"], false);
            assert_eq!(page["remoteErrors"], errors);
            assert!(page["hint"].as_str().unwrap().contains("remoteErrors"));
            let mut last = json!({key:[{},{}],"total":8});
            normalize_sessiongraph_response(&mut last, op, 6, None);
            assert_eq!(last["hasMore"], false);
            assert!(last["nextOffset"].is_null());
            assert_eq!(last["truncated"], false);
        }
        for op in ["search", "recall"] {
            let mut page = json!({"cards":[{"digest":"中文…"}], "total":1, "truncated":false});
            normalize_sessiongraph_response(&mut page, op, 0, Some(4));
            assert_eq!(page["truncated"], true);
            assert_eq!(page["hasMore"], false);
            assert!(page["nextOffset"].is_null());
        }
        let mut hit = json!({"hits":[{}],"total":1,"truncated":true});
        normalize_sessiongraph_response(&mut hit, "search", 0, Some(1));
        assert_eq!(hit["hasMore"], false);
        let mut capped = json!({"cards":[],"total":500,"candidateCapped":true});
        normalize_sessiongraph_response(&mut capped, "recall", 200, None);
        assert_eq!(capped["candidateCapped"], true);
        assert!(capped["nextOffset"].is_null());
    }

    fn memory_params(value: Value) -> FlockMemoryParams {
        serde_json::from_value(value).unwrap()
    }

    async fn test_context(server: &FlockMcpServer) -> RequestContext<RoleServer> {
        use rmcp::transport::streamable_http_server::session::SessionManager;

        let (_, transport) = build_mcp_session_manager().create_session().await.unwrap();
        let service = rmcp::service::serve_directly(server.clone(), transport, None);
        RequestContext::new(rmcp::model::RequestId::Number(1), service.peer().clone())
    }

    async fn admin_context(server: &FlockMcpServer) -> RequestContext<RoleServer> {
        let mut ctx = test_context(server).await;
        let (mut parts, _) = http::Request::new(()).into_parts();
        parts.extensions.insert(AuthRole::Admin);
        ctx.extensions.insert(parts);
        ctx
    }

    fn context_with_request(
        base: &RequestContext<RoleServer>,
        role: Option<AuthRole>,
        peer: Option<&str>,
    ) -> RequestContext<RoleServer> {
        let mut request = http::Request::builder().uri("/mcp");
        if let Some(role) = role {
            request = request.extension(role);
        }
        if let Some(peer) = peer {
            request = request.header("x-flock-peer", peer);
        }
        let (parts, _) = request.body(()).unwrap().into_parts();
        let mut ctx = base.clone();
        ctx.extensions.insert(parts);
        ctx
    }

    fn assert_permission_denied(err: ErrorData) {
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(err.data.unwrap()["code"], "permission_denied");
    }

    async fn memory(server: &FlockMcpServer, args: Value) -> Value {
        let result = server
            .flock_memory(admin_context(server).await, Parameters(memory_params(args)))
            .await
            .unwrap();
        serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap()
    }

    #[tokio::test]
    async fn memory_retrieval_uses_real_index_cards_details_and_event_windows() {
        let dir = tempfile::tempdir().unwrap();
        let dsh = dir.path().join("sessions");
        for id in ["first", "second", "third"] {
            let session = dsh.join("ws").join(id);
            fs::create_dir_all(&session).unwrap();
            let rows = [
                json!({"type":"session","version":4,"id":id,"createdAt":1000,"cwd":"/ws"}),
                json!({"type":"user/message","seq":1,"time":1001,"data":{"turn":1,"source":{"kind":"user"},
                    "content":[{"type":"text","text":"check pagination across sessions"}]}}),
                json!({"type":"tool/call","seq":2,"time":1002,"data":{"turn":1,"name":"read_file",
                    "arguments":{"path":"src/main.rs"}}}),
                json!({"type":"tool/result","seq":3,"time":1003,"data":{"turn":1,"output":"done"}}),
            ];
            let text = rows
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(
                session.join("session.v4.jsonl.zstd"),
                zstd::encode_all(text.as_bytes(), 1).unwrap(),
            )
            .unwrap();
        }
        let mut cfg = flock_sessiongraph::SessionGraphConfig::isolated(dir.path().join("sg.db"));
        cfg.dsh_sessions_root = Some(dsh);
        let engine = Arc::new(flock_sessiongraph::SessionGraphEngine::new(cfg));
        engine.index(Default::default()).unwrap();
        let server = FlockMcpServer::new(HubState::with_sessiongraph(
            flock_store::FlockStore::open_in_memory().unwrap(),
            engine,
        ));
        let invalid =
            serde_json::from_value(json!({"operation":"index","force":true,"source":"unknown"}))
                .unwrap();
        let err = server
            .flock_sessiongraph(admin_context(&server).await, Parameters(invalid))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
        for (mode, key) in [("cards", "cards"), ("search", "hits")] {
            let page = memory(
                &server,
                json!({"action":"index","mode":mode,"query":"pagination",
                "workspace":"/ws","offset":1,"limit":1}),
            )
            .await;
            assert_eq!(page[key].as_array().unwrap().len(), 1, "{page}");
            assert_eq!(page["nextOffset"], 2, "{page}");
            assert_eq!(page["hasMore"], true);
        }
        let clipped = memory(
            &server,
            json!({"action":"index","query":"pagination","maxSnippetChars":2}),
        )
        .await;
        assert_eq!(clipped["truncated"], true);
        assert_eq!(clipped["hasMore"], false);
        let timeline = memory(&server, json!({"action":"timeline","limit":2})).await;
        assert_eq!(timeline["nextOffset"], 2);
        let details = memory(
            &server,
            json!({"action":"details","sessionId":"first","seq":2}),
        )
        .await;
        assert_eq!(details["window"]["foldTools"], true);
        assert_eq!(details["window"]["aroundSeq"], 2);
        let event = memory(
            &server,
            json!({"action":"evidence","session_id":"first","seq":2,
            "window_before":1,"window_after":1}),
        )
        .await;
        assert_eq!(event["event"]["seq"], 2);
        assert_eq!(event["before"][0]["seq"], 1);
        assert_eq!(event["after"][0]["seq"], 3);
        for args in [
            json!({"action":"details"}),
            json!({"action":"evidence","session_id":"first"}),
            json!({"action":"index","mode":"unknown"}),
            json!({"action":"timeline","source":"unknown"}),
        ] {
            assert!(
                server
                    .flock_memory(
                        admin_context(&server).await,
                        Parameters(memory_params(args))
                    )
                    .await
                    .is_err()
            );
        }
    }

    fn vault_test_state(dir: &Path, index: &Path) -> Arc<HubState> {
        let asset_paths = flock_assets::AssetPaths::for_sandbox(
            dir.into(),
            dir.into(),
            dir.join("dsh"),
            dir.join("gemini"),
            dir.join("repo"),
        );
        let agy_adapter = crate::state::isolated_antigravity(&asset_paths);
        HubState::with_all_options_and_adapter(
            flock_store::FlockStore::open_in_memory().unwrap(),
            None,
            crate::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(index)),
            dir.join("sessiongraph.json"),
            Arc::new(crate::LiveHarnessManager),
            asset_paths,
            agy_adapter,
        )
    }

    fn assert_module_required(err: ErrorData, expected_module: &str) {
        let data = err.data.expect("module_required error data");
        assert_eq!(data["code"], "module_required", "got: {data}");
        assert_eq!(data["module"], expected_module, "got: {data}");
        assert!(
            data["install_hint"].as_str().is_some_and(|s| !s.is_empty()),
            "missing install_hint: {data}"
        );
    }

    #[tokio::test]
    async fn graph_and_vault_require_the_current_http_role() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        let server = FlockMcpServer::new(vault_test_state(dir, &dir.join("sg.db")));
        let base = test_context(&server).await;
        let request = |role: Option<AuthRole>, hint: Option<&str>| {
            let mut req = http::Request::builder().uri("/mcp");
            if let Some(role) = role {
                req = req.extension(role);
            }
            if let Some(hint) = hint {
                req = req.header("x-flock-peer", hint);
            }
            let mut ctx = base.clone();
            ctx.extensions.insert(req.body(()).unwrap().into_parts().0);
            ctx
        };
        let denied = |err: ErrorData| {
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
            assert_eq!(err.data.unwrap()["code"], "permission_denied");
        };
        for ctx in [
            base.clone(),
            request(None, None),
            request(Some(AuthRole::Peer), None),
            request(Some(AuthRole::Peer), Some("human")),
            request(Some(AuthRole::Peer), Some("admin")),
            request(Some(AuthRole::Federation), None),
        ] {
            let params = serde_json::from_value(json!({"operation":"index"})).unwrap();
            denied(
                server
                    .flock_sessiongraph(ctx.clone(), Parameters(params))
                    .await
                    .unwrap_err(),
            );
            for args in [
                json!({"action":"evidence","sessionId":"alpha","seq":1}),
                json!({"action":"vault_save","type":"user","content":"notes"}),
                json!({"action":"vault_delete","id":"brief"}),
                json!({"action":"vault_consolidate","dry_run":true}),
            ] {
                denied(
                    server
                        .flock_memory(ctx.clone(), Parameters(memory_params(args)))
                        .await
                        .unwrap_err(),
                );
            }
        }
        for action in ["context", "vault_list"] {
            for role in [
                Some(AuthRole::Admin),
                Some(AuthRole::Peer),
                None,
                Some(AuthRole::Federation),
            ] {
                let ctx = request(role, None);
                let params = Parameters(memory_params(json!({"action":action})));
                let result = server.flock_memory(ctx, params).await;
                if role == Some(AuthRole::Federation) {
                    denied(result.unwrap_err());
                } else {
                    assert_module_required(result.unwrap_err(), "memory");
                }
            }
        }
        // Keep the same rmcp peer and vary only the current HTTP request.
        for role in [AuthRole::Admin, AuthRole::Peer, AuthRole::Admin] {
            let ctx = request(Some(role), Some("dsh"));
            let preview = memory_params(json!({"action":"vault_consolidate","dryRun":true}));
            let result = server.flock_memory(ctx, Parameters(preview)).await;
            if role == AuthRole::Admin {
                assert_module_required(result.unwrap_err(), "memory");
            } else {
                denied(result.unwrap_err());
            }
        }
        let federation = request(Some(AuthRole::Federation), None);
        let status = serde_json::from_value(json!({"operation":"status"})).unwrap();
        denied(
            server
                .flock_sessiongraph(federation, Parameters(status))
                .await
                .unwrap_err(),
        );
        assert!(!dir.join("memory").exists());
    }

    #[tokio::test]
    async fn list_tools_keeps_enabled_installed_modules_before_sidecars_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = flock_core::ModulesConfig::default();
        for id in [ModuleId::Worktree, ModuleId::Memory] {
            let bin = dir.path().join(id.binary_filename());
            std::fs::write(&bin, b"").unwrap();
            let entry = config.entry_mut(id);
            entry.binary_path = Some(bin.to_string_lossy().into_owned());
            entry.enabled = true;
        }
        flock_core::save_modules_config(&dir.path().join("modules.toml"), &config).unwrap();
        let state = vault_test_state(dir.path(), &dir.path().join("sg.db"));
        let server = FlockMcpServer::new(Arc::clone(&state));
        let ctx = test_context(&server).await;
        let listed = server.list_tools(None, ctx.clone()).await.unwrap();
        for id in [ModuleId::Worktree, ModuleId::Memory] {
            assert!(!state.modules.is_module_ready(id).await);
            let name = format!("flock_{id}");
            assert!(
                listed.tools.iter().any(|t| t.name == name),
                "missing {name}"
            );
        }

        let memory_err = server
            .flock_memory(ctx, Parameters(memory_params(json!({"action":"context"}))))
            .await
            .unwrap_err();
        let worktree_err = worktree(&server, json!({"operation":"list"}))
            .await
            .unwrap_err();
        for (id, err) in [("memory", memory_err), ("worktree", worktree_err)] {
            assert!(err.message.contains("retry"), "{err:?}");
            let data = err.data.unwrap();
            assert_eq!(data["code"], "module_not_ready");
            assert_eq!(data["module"], id);
            assert_eq!(data["retryable"], true);
        }
    }

    #[tokio::test]
    async fn connected_peers_receive_module_tool_list_changes() {
        let dir = tempfile::tempdir().unwrap();
        let state = vault_test_state(dir.path(), &dir.path().join("sg.db"));
        let mut clients = Vec::new();
        for _ in 0..2 {
            let server = FlockMcpServer::new(state.clone());
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let sink = futures_util::sink::unfold(
                tx,
                |tx, msg: rmcp::service::TxJsonRpcMessage<RoleServer>| async move {
                    tx.send(serde_json::to_value(msg).unwrap()).unwrap();
                    Ok::<_, std::io::Error>(tx)
                },
            );
            let service = rmcp::service::serve_directly(
                server.clone(),
                (Box::pin(sink), futures_util::stream::pending()),
                None,
            );
            server.subscribe_tools(service.peer().clone());
            server.subscribe_tools(service.peer().clone());
            clients.push((service, rx));
        }
        let mut config = state.modules.config_snapshot().await;
        for id in [ModuleId::Memory, ModuleId::Worktree] {
            for enabled in [true, false] {
                config.entry_mut(id).enabled = enabled;
                flock_core::save_modules_config(state.modules.config_path(), &config).unwrap();
                state.modules.reload_config().await.unwrap();
                for (_, rx) in &mut clients {
                    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(msg["method"], "notifications/tools/list_changed");
                }
            }
        }
        let changes = state.modules.tool_list_changes();
        state.modules.reload_config().await.unwrap();
        config.entry_mut(ModuleId::Iroh).enabled = true;
        flock_core::save_modules_config(state.modules.config_path(), &config).unwrap();
        state.modules.reload_config().await.unwrap();
        assert!(!changes.has_changed().unwrap());
    }

    #[tokio::test]
    async fn list_tools_filters_disabled_modules_and_keeps_sessiongraph() {
        let dir = tempfile::tempdir().unwrap();
        let state = vault_test_state(dir.path(), &dir.path().join("sg.db"));
        let server = FlockMcpServer::new(Arc::clone(&state));
        let ctx = test_context(&server).await;

        let names: BTreeSet<String> = server
            .list_tools(None, ctx.clone())
            .await
            .unwrap()
            .tools
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        assert!(names.contains("flock_sessiongraph"));
        assert!(!names.contains("flock_worktree"));
        assert!(!names.contains("flock_memory"));

        // Direct calls return structured module_required errors with install hint.
        let wt_err = server
            .flock_worktree(
                ctx.clone(),
                Parameters(serde_json::from_value(json!({"operation":"list"})).unwrap()),
            )
            .await
            .unwrap_err();
        assert_module_required(wt_err, "worktree");

        let mem_err = server
            .flock_memory(
                ctx.clone(),
                Parameters(memory_params(json!({"action":"vault_list"}))),
            )
            .await
            .unwrap_err();
        assert_module_required(mem_err, "memory");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin_dir = dir.path().join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            for module in [ModuleId::Worktree, ModuleId::Memory] {
                let bin = bin_dir.join(module.binary_filename());
                let py = format!(
                    r#"#!/usr/bin/env python3
import http.server, json, sys, threading
if "--version" in sys.argv:
    print("mock 0.4.0-beta.7")
    sys.exit(0)
token = sys.argv[sys.argv.index("--token") + 1]
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health" and self.headers.get("Authorization") == f"Bearer {{token}}":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{{"ok":true,"module":"{}","version":"0.4.0-beta.7"}}')
        else:
            self.send_response(401)
            self.end_headers()
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({{"type": "ready", "port": srv.server_address[1], "version": "0.4.0-beta.7"}}), flush=True)
sys.stdin.read()
srv.shutdown()
"#,
                    module.as_str()
                );
                std::fs::write(&bin, py).unwrap();
                std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
                state.modules.enable_module(&state, module).await.unwrap();
            }

            let names: BTreeSet<String> = server
                .list_tools(None, ctx)
                .await
                .unwrap()
                .tools
                .into_iter()
                .map(|t| t.name.to_string())
                .collect();
            assert!(names.contains("flock_sessiongraph"));
            assert!(names.contains("flock_worktree"));
            assert!(names.contains("flock_memory"));

            state.modules.shutdown_all(&state).await;
            let ctx = test_context(&server).await;
            let listed = server.list_tools(None, ctx.clone()).await.unwrap();
            assert!(
                !listed
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_ref(), "flock_memory" | "flock_worktree"))
            );
            let err = worktree(&server, json!({"operation":"remove","id":"unknown"}))
                .await
                .unwrap_err();
            assert_module_required(err, "worktree");
            let err = server
                .flock_memory(ctx, Parameters(memory_params(json!({"action":"context"}))))
                .await
                .unwrap_err();
            assert_module_required(err, "memory");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_memory_proxies_vault_actions_etag_and_sync_warning() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mock_bin = bin_dir.join(ModuleId::Memory.binary_filename());
        let py = r##"#!/usr/bin/env python3
import http.server, json, sys, threading
if "--version" in sys.argv:
    print("flock-memory 0.4.0-beta.7")
    sys.exit(0)
token = sys.argv[sys.argv.index("--token") + 1]
class H(http.server.BaseHTTPRequestHandler):
    def _auth(self):
        return self.headers.get("Authorization") == f"Bearer {token}"
    def _reply(self, status, body, headers=None):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if headers:
            for k, v in headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        if self.path == "/health":
            return self._reply(200, {"ok": True, "module": "memory", "version": "0.4.0-beta.7"})
        if self.path.startswith("/api/v1/sessiongraph/vault-search?"):
            from urllib.parse import urlparse, parse_qs
            params = parse_qs(urlparse(self.path).query)
            return self._reply(200, {"kind":"vault", "notes": [], "queryParams":params})
        if self.path.startswith(("/api/v1/sessiongraph/vault", "/internal/context/notes")):
            return self._reply(200, {
                "more": False,
                "notes": [{
                    "id": "n1", "scope": "global", "type": "user", "title": "Pref",
                    "content": "Prefer concise diffs", "workspace": None, "agent": None,
                    "tags": ["style"], "draft": False, "updated_at": 1700000000000,
                    "staleness_days": 30, "stale": False, "etag": "note-etag-1"
                }],
                "total": 1, "etag": "snap-etag-1", "indexLines": 1, "indexBytes": 24,
                "stalenessDays": 30, "stale": False, "memoryMd": "# Mem\n", "warnings": [],
            }, {"ETag": '"snap-etag-1"'})
        self._reply(404, {"status": 404, "error": "not found"})
    def do_POST(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        if self.path == "/api/v1/sessiongraph/vault":
            if self.headers.get("If-Match") == "stale":
                return self._reply(412, {"status": 412, "error": "ETag mismatch"})
            return self._reply(200, {
                "note": {
                    "id": body["id"], "scope": body["scope"], "type": body["type"],
                    "title": body.get("title", ""), "content": body["content"],
                    "workspace": body.get("workspace"), "agent": body.get("agent"),
                    "tags": body.get("tags", []), "draft": body.get("draft", False),
                    "updated_at": 1700000000000, "staleness_days": 30, "stale": False,
                    "etag": "note-etag-2"
                },
                "etag": "snap-etag-2", "indexLines": 1, "indexBytes": 24,
                "memory_md": "# Mem\n", "warnings": [],
            }, {"ETag": '"snap-etag-2"'})
        if self.path == "/api/v1/sessiongraph/vault/consolidate":
            return self._reply(200, {
                "etag": "snap-etag-3", "memory_md": "# Mem\n", "would_remove": [],
                "dry_run": body.get("dry_run", False), "scanned": 1, "duplicates": 0,
                "merged": 0, "removed": 0, "stale_removed": 0,
                "index_lines": 1, "index_bytes": 6, "warnings": [],
            })
        self._reply(404, {"status": 404, "error": "not found"})
    def do_DELETE(self):
        if not self._auth():
            return self._reply(401, {"status": 401, "error": "unauthorized"})
        if self.path.startswith("/api/v1/sessiongraph/vault/"):
            return self._reply(200, {"deleted": True, "id": "n1", "etag": "snap-etag-4"},
                               {"ETag": '"snap-etag-4"', "x-flock-memory-sync": "pending"})
        self._reply(404, {"status": 404, "error": "not found"})
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({"type": "ready", "port": srv.server_address[1], "version": "0.4.0-beta.7"}), flush=True)
sys.stdin.read()
srv.shutdown()
"##;
        std::fs::write(&mock_bin, py).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = vault_test_state(dir.path(), &dir.path().join("sg.db"));
        state
            .modules
            .enable_module(&state, ModuleId::Memory)
            .await
            .unwrap();
        let server = FlockMcpServer::new(Arc::clone(&state));

        for mode in ["vault", "combined"] {
            let result = memory(
                &server,
                json!({"action":"index","mode":mode,"query":"数据库","workspace":"/one/app","agent":"test"}),
            )
            .await;
            assert_eq!(result["kind"], "vault");
            assert_eq!(result["queryParams"]["workspace"][0], "/one/app");
            assert_eq!(result["queryParams"]["query"][0], "数据库");
            assert_eq!(
                result["queryParams"]["history"][0] == "true",
                mode == "combined"
            );
        }
        let list = memory(&server, json!({"action":"vault_list"})).await;
        assert_eq!(list["total"], 1);
        assert_eq!(list["hasMore"], false);

        let ctx = memory(&server, json!({"action":"context"})).await;
        assert!(
            ctx["context"]
                .as_str()
                .unwrap()
                .contains("Prefer concise diffs")
        );

        let saved = memory(
            &server,
            json!({"action":"vault_save","id":"n1","type":"user","content":"updated"}),
        )
        .await;
        assert_eq!(saved["etag"], "snap-etag-2");

        let mismatch = server
            .flock_memory(
                admin_context(&server).await,
                Parameters(memory_params(
                    json!({"action":"vault_save","id":"n1","type":"user","content":"x","if_match":"stale"}),
                )),
            )
            .await
            .unwrap_err();
        assert_eq!(mismatch.code, ErrorCode(-32010));
        assert_eq!(mismatch.data.unwrap()["code"], "MEMORY_ETAG_MISMATCH");

        let consolidated = memory(
            &server,
            json!({"action":"vault_consolidate","dry_run":true}),
        )
        .await;
        assert_eq!(consolidated["indexLines"], 1);
        assert_eq!(consolidated["indexBytes"], 6);

        let deleted = memory(&server, json!({"action":"vault_delete","id":"n1"})).await;
        assert_eq!(deleted["deleted"], true);
        assert_eq!(deleted["warnings"], json!([memory_v2::SYNC_PENDING]));

        state.modules.shutdown_all(&state).await;
    }

    #[test]
    fn context_counts_the_pretty_mcp_payload_including_escapes_and_multibyte_text() {
        let body = "中文📚🐦\n\"escaped\"\\ ".repeat(500);
        let note = VaultNote {
            id: "summary".into(),
            scope: "global".into(),
            kind: "feedback".into(),
            title: String::new(),
            content: body,
            workspace: None,
            agent: None,
            tags: vec![],
            draft: false,
            updated_at: now_unix_ms(),
            staleness_days: 30,
            stale: false,
            etag: "test-etag".into(),
        };
        let notes = [note];
        for limit in [None, Some(1000), Some(323), Some(160)] {
            let response = memory_context_response(&notes, false, limit.unwrap_or(1000)).unwrap();
            let result = json_result(response.clone()).unwrap();
            let actual = &result.content[0].as_text().unwrap().text;
            assert!(actual.len() <= limit.unwrap_or(1000));
            assert_eq!(response["tokens"], actual.len());
            assert_eq!(response["truncated"], true);
            let text = response["context"].as_str().unwrap();
            assert!(text.contains("中文📚"));
            assert!(text.ends_with('…') && !text.contains('\u{fffd}'));
        }
        for budget in [2, 20, 50, 64, 90] {
            let value = memory_context_response(&notes, false, budget).unwrap();
            assert!(serde_json::to_vec_pretty(&value).unwrap().len() <= budget);
        }
        let mut pair = [notes[0].clone(), notes[0].clone()];
        pair[0].content = "中文".into();
        pair[1].id = "second".into();
        for budget in 2..=256 {
            let value = memory_context_response(&pair, false, budget).unwrap();
            let bytes = serde_json::to_vec_pretty(&value).unwrap().len();
            assert!(bytes <= budget);
            if let Some(tokens) = value.get("tokens") {
                assert_eq!(tokens, bytes);
            }
            let text = value["context"].as_str().unwrap_or_default();
            if let Some(ids) = value["noteIds"].as_array() {
                assert_eq!(
                    ids.len(),
                    text.matches('[').count(),
                    "budget={budget} {value}"
                );
            }
        }
    }

    #[tokio::test]
    async fn memory_rejects_invalid_if_match_before_sending_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let state = vault_test_state(dir.path(), &dir.path().join("sg.db"));
        for action in ["vault_save", "vault_delete", "vault_consolidate"] {
            for condition in ["bad\nvalue", "bad\rvalue", "bad\0value", "雪"] {
                let params = memory_params(json!({
                    "action": action, "id":"one", "type":"user", "content":"updated",
                    "if_match": condition,
                }));
                let err = run_vault_action(&state, &params).await.unwrap_err();
                assert_eq!(err.data.unwrap()["code"], "invalid_request");
            }
        }
    }

    #[test]
    fn invalid_note_components_and_missing_fields_never_write() {
        for id in [
            "..",
            "../outside",
            "file/name",
            "x\\y",
            ".hidden",
            "NUL",
            "CON.txt",
            "a:b",
        ] {
            assert!(
                validate_memory_params(&memory_params(
                    json!({"action":"vault_save","id":id,"type":"project","content":"text"})
                ))
                .is_err()
            );
        }
        for input in [
            json!({"action":"vault_save","scope":"workspace","type":"project","content":"text"}),
            json!({"action":"vault_save","scope":"agent","agent":"..","type":"reference","content":"text"}),
            json!({"action":"vault_save","scope":"unknown","type":"user","content":"text"}),
            json!({"action":"vault_save","type":"invalid","content":"text"}),
            json!({"action":"vault_save","type":"feedback"}),
            json!({"action":"vault_delete"}),
            json!({"action":"context","max_tokens":0}),
            json!({"action":"context","max_tokens":1}),
            json!({"action":"context","max_tokens":1001}),
        ] {
            assert!(validate_memory_params(&memory_params(input)).is_err());
        }
    }

    fn send_test_server() -> FlockMcpServer {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        for (id, alias) in [
            ("chatgpt", "codex"),
            ("codebuddy_cn", "cb_alias"),
            ("alpha", "a-alias"),
        ] {
            state
                .store
                .upsert_peer(&flock_core::PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![alias.into()],
                    harness_kind: flock_core::HarnessKind::DshDesktop,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: flock_core::PeerEndpoint::Local,
                    permissions: flock_core::PeerPermissions::default(),
                })
                .unwrap();
        }
        state
            .store
            .upsert_session(&flock_core::SessionRef {
                peer_id: "chatgpt".into(),
                session_id: "sid-chatgpt-only".into(),
                title: None,
                workspace_path: None,
                run_state: flock_core::RunState::Idle,
                updated_at: 1,
                summary: None,
                stalled: false,
                busy_since: None,
            })
            .unwrap();
        FlockMcpServer::new(state)
    }

    fn request_ctx_with_uri(
        base: &RequestContext<RoleServer>,
        uri: &str,
        role: AuthRole,
        headers: &[(&str, &str)],
    ) -> RequestContext<RoleServer> {
        let mut req = http::Request::builder().uri(uri).extension(role);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let mut ctx = base.clone();
        ctx.extensions.insert(req.body(()).unwrap().into_parts().0);
        ctx
    }

    #[tokio::test]
    async fn flock_send_never_defaults_to_human_and_resolves_identity() {
        let server = send_test_server();
        let base = test_context(&server).await;

        let make_params = |from_peer: Option<&str>, from_session: Option<&str>| -> SendParams {
            serde_json::from_value(json!({
                "from_peer": from_peer,
                "from_session": from_session,
                "room_id": "mcp-sender-room",
                "targets": [{ "peer_id": "alpha" }],
                "content": "hello from sender test",
            }))
            .unwrap()
        };

        // 1. Missing identity completely -> rejected (never defaults to human) for both Peer and Admin.
        for role in [AuthRole::Peer, AuthRole::Admin] {
            let ctx = request_ctx_with_uri(&base, "/mcp", role, &[]);
            let err = server
                .flock_send(ctx, Parameters(make_params(None, None)))
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
            assert!(
                err.message.contains("missing peer identity"),
                "unexpected error: {}",
                err.message
            );
        }

        // 2. Duplicate / comma-combined x-flock-peer header without fallback -> rejected.
        let bad_hdr_ctx = request_ctx_with_uri(
            &base,
            "/mcp",
            AuthRole::Peer,
            &[("x-flock-peer", "chatgpt,alpha")],
        );
        assert!(
            server
                .flock_send(bad_hdr_ctx, Parameters(make_params(None, None)))
                .await
                .is_err()
        );

        // 3. Peer credentials claiming human or mismatched sender -> permission_denied.
        for (uri, hdrs, from_peer) in [
            ("/mcp", vec![], Some("human")),
            ("/mcp", vec![], Some("@HuMaN")),
            ("/mcp?peer=human", vec![], None),
            ("/mcp", vec![("x-flock-peer", "chatgpt")], Some("human")),
            ("/mcp", vec![("x-flock-peer", "chatgpt")], Some("codebuddy")),
            ("/mcp?peer=chatgpt", vec![], Some("codebuddy")),
        ] {
            let ctx = request_ctx_with_uri(&base, uri, AuthRole::Peer, &hdrs);
            assert_permission_denied(
                server
                    .flock_send(ctx, Parameters(make_params(from_peer, None)))
                    .await
                    .unwrap_err(),
            );
        }

        // 4. Admin context with non-human peer header cannot spoof human in params.
        let admin_spoof = request_ctx_with_uri(
            &base,
            "/mcp",
            AuthRole::Admin,
            &[("x-flock-peer", "chatgpt")],
        );
        assert_permission_denied(
            server
                .flock_send(admin_spoof, Parameters(make_params(Some("human"), None)))
                .await
                .unwrap_err(),
        );

        // 5. Federation caller denied.
        let fed_ctx = request_ctx_with_uri(&base, "/mcp?peer=chatgpt", AuthRole::Federation, &[]);
        assert_permission_denied(
            server
                .flock_send(fed_ctx, Parameters(make_params(None, None)))
                .await
                .unwrap_err(),
        );

        for reserved in [crate::goal::GOAL_SYSTEM_PEER, "goal-system"] {
            let ctx = request_ctx_with_uri(&base, "/mcp", AuthRole::Peer, &[]);
            assert_permission_denied(
                server
                    .flock_send(ctx, Parameters(make_params(Some(reserved), None)))
                    .await
                    .unwrap_err(),
            );
        }

        // 6. Percent-encoded ?peer= query resolves canonically (not human).
        let encoded_ctx = request_ctx_with_uri(&base, "/mcp?peer=cb%5Falias", AuthRole::Peer, &[]);
        let res = server
            .flock_send(encoded_ctx, Parameters(make_params(None, None)))
            .await
            .unwrap();
        let body: Value =
            serde_json::from_str(res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let msg = server
            .state
            .store
            .get_message(body["message_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(msg.from_peer, "codebuddy_cn");

        // 7. Missing header/query/from_peer BUT unique from_session infers peer instead of human.
        // Session inference must not give a non-member access to an existing room.
        let session_ctx = request_ctx_with_uri(&base, "/mcp", AuthRole::Peer, &[]);
        assert_permission_denied(
            server
                .flock_send(
                    session_ctx.clone(),
                    Parameters(make_params(None, Some("sid-chatgpt-only"))),
                )
                .await
                .unwrap_err(),
        );
        server
            .state
            .store
            .add_room_members(&msg.room_id, &["chatgpt".into()])
            .unwrap();
        let res = server
            .flock_send(
                session_ctx,
                Parameters(make_params(None, Some("sid-chatgpt-only"))),
            )
            .await
            .unwrap();
        let body: Value =
            serde_json::from_str(res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let msg = server
            .state
            .store
            .get_message(body["message_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(msg.from_peer, "chatgpt");

        // 8. Admin with explicit from_peer="human" still works.
        let admin_human = request_ctx_with_uri(&base, "/mcp", AuthRole::Admin, &[]);
        let res = server
            .flock_send(admin_human, Parameters(make_params(Some("human"), None)))
            .await
            .unwrap();
        let body: Value =
            serde_json::from_str(res.content[0].as_text().unwrap().text.as_str()).unwrap();
        let msg = server
            .state
            .store
            .get_message(body["message_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(msg.from_peer, "human");
    }
}

#[test]
fn vault_delete_encodes_one_path_segment() {
    assert_eq!(encode_path_segment("a b"), "a%20b");
    assert_ne!(encode_path_segment("a+b"), encode_path_segment("a b"));
    assert_eq!(encode_path_segment("a%b"), "a%25b");
    assert_eq!(encode_path_segment("雪"), "%E9%9B%AA");
}
