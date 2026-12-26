use crate::auth::AuthRole;
use crate::goal::CallerIdentity;
use crate::inbox::{
    DEFAULT_ANTIGRAVITY_WAIT_SECS, DEFAULT_PULL_INBOX_WAIT_SECS, MAX_WAIT_INBOX_SECS,
};
use crate::queue::validate_and_enqueue;
use crate::state::HubState;
use flock_core::{
    now_unix_ms, now_unix_secs, truncate_utf8_bytes, Attachment, CommandLogEntry,
    CreateGoalRequest, GoalCallbackMode, GoalControlRequest, GoalStatus, GoalTaskInput,
    GoalTaskReportRequest, GoalTaskStatus, RunState, SendMessageRequest, SessionFilter, SessionRef,
    SessionStrategy, TargetRoute, WsUiEvent, COMMAND_LOG_MAX_OUTPUT_BYTES,
};
use flock_sessiongraph::{SessionGraphError, SessionGraphQuery};
use axum::http;
use rmcp::{
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData, RoleServer,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone)]
pub struct FlockMcpServer {
    state: Arc<HubState>,
}

impl FlockMcpServer {
    pub fn new(state: Arc<HubState>) -> Self {
        Self { state }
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

fn resolve_peer_token(state: &HubState, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("human") {
        return trimmed.to_string();
    }
    state
        .store
        .resolve_peer(trimmed)
        .ok()
        .flatten()
        .map(|p| p.id)
        .unwrap_or_else(|| trimmed.to_string())
}

fn caller_peer_from_ctx(state: &HubState, ctx: &RequestContext<RoleServer>) -> Option<String> {
    let parts = ctx.extensions.get::<http::request::Parts>()?;
    if let Some(hdr) = parts
        .headers
        .get("x-flock-peer")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = hdr.trim();
        if !trimmed.is_empty() {
            return Some(resolve_peer_token(state, trimmed));
        }
    }
    if let Some(query) = parts.uri.query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "peer"
                && !v.trim().is_empty()
            {
                return Some(resolve_peer_token(state, v));
            }
        }
    }
    None
}

fn auth_role_from_ctx(ctx: &RequestContext<RoleServer>) -> AuthRole {
    ctx.extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<AuthRole>())
        .copied()
        .unwrap_or(AuthRole::Peer)
}

fn goal_caller_from_mcp_ctx(
    state: &HubState,
    ctx: &RequestContext<RoleServer>,
) -> Result<CallerIdentity, ErrorData> {
    let role = auth_role_from_ctx(ctx);
    let Some(peer_raw) = caller_peer_from_ctx(state, ctx) else {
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
        flock_core::FlockError::InvalidRequest(msg) => ErrorData::invalid_params(
            msg,
            Some(json!({ "code": "invalid_request" })),
        ),
        flock_core::FlockError::PermissionDenied(msg) => ErrorData::invalid_params(
            msg,
            Some(json!({ "code": "permission_denied" })),
        ),
        flock_core::FlockError::NotFound(msg) => ErrorData::invalid_params(
            msg,
            Some(json!({ "code": "not_found" })),
        ),
        other => ErrorData::internal_error(
            other.to_string(),
            Some(json!({ "code": "internal_error" })),
        ),
    }
}

fn map_sg_err(err: SessionGraphError) -> ErrorData {
    match err {
        SessionGraphError::InvalidRequest(msg) | SessionGraphError::NotFound(msg) => {
            ErrorData::invalid_params(msg, None)
        }
        SessionGraphError::Corrupt(msg) | SessionGraphError::Io(msg) => {
            ErrorData::internal_error(msg, None)
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    /// Target peer ID or configured alias (e.g. "dsh", "antigravity", "chatgpt", "claude" or alias "cc", "grok", "codebuddy_cn", "zcode" / "zc", "qoder" / "qodercli", or "kimi" / "kimi-code").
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

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SessionGraphParams {
    /// Operation: "recall" (recommended L2 thin-card BM25+vector hybrid recall), "search" (default; delegates to "recall" when mode="cards"), "session", "event", "trace", "timeline", "workspaces", "status", "touched", or "index".
    #[serde(default)]
    pub operation: Option<String>,
    /// Query mode (for "search": set "cards" to delegate to L2 thin-card "recall").
    #[serde(default)]
    pub mode: Option<String>,
    /// Search or recall query string (BM25 + offline local vector RRF hybrid search).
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
    pub window_turns: Option<usize>,
    /// Fold heavy tool call/result payloads into compact `[tool_folded]` placeholders in "session" output (default true; expand individual entries via operation="event" + seq).
    #[serde(default, alias = "foldTools")]
    pub fold_tools: Option<bool>,
    /// Hard UTF-8 char budget for "session" output (default 10000; 0 disables budget cap).
    #[serde(default, alias = "maxChars")]
    pub max_chars: Option<usize>,
    /// Workspace path filter.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Source filter ("dsh", "antigravity", "chatgpt", "claude", "grok", "codebuddy", "zcode", "qoder", "kimi", "flock_rooms").
    #[serde(default)]
    pub source: Option<String>,
    /// Lower bound timestamp in Unix ms.
    #[serde(default, alias = "since")]
    pub after: Option<i64>,
    /// Upper bound timestamp in Unix ms.
    #[serde(default, alias = "until")]
    pub before: Option<i64>,
    /// Entry kind filter (e.g. ["user", "assistant", "tool", "tool_result", "title"]).
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// Maximum results to return (default 5 for "recall", 20 for "search", 50 for unwindowed "session").
    #[serde(default)]
    pub limit: Option<usize>,
    /// Pagination offset.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Deduplicate search hits by session.
    #[serde(default, alias = "dedupeBySession")]
    pub dedupe_by_session: Option<bool>,
    /// Event sequence number (for "event" and "trace").
    #[serde(default)]
    pub seq: Option<i64>,
    /// Context entries before seq (for "event").
    #[serde(default, alias = "windowBefore")]
    pub window_before: Option<usize>,
    /// Context entries after seq (for "event").
    #[serde(default, alias = "windowAfter")]
    pub window_after: Option<usize>,
    /// Lineage depth (for "trace").
    #[serde(default)]
    pub depth: Option<usize>,
    /// Max snippet length in UTF-16 code units.
    #[serde(default, alias = "maxSnippetChars")]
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
    /// Optional federation node scope: "all" (default for search/recall/timeline/workspaces/status), "local", or a remote hub ID / peer_prefix / node_id.
    #[serde(default)]
    pub node: Option<String>,
}

#[inline]
fn apply_v6_sessiongraph_fields(
    _q: &mut SessionGraphQuery,
    _has_errors: Option<bool>,
    _file: Option<String>,
    _before_seq: Option<i64>,
) {
    // TODO(v6-wire): uncomment after merging sg-core (adds has_errors, file, before_seq to SessionGraphQuery)
    // _q.has_errors = _has_errors;
    // _q.file = _file;
    // _q.before_seq = _before_seq;
}

impl SessionGraphParams {
    /// Converts MCP parameters into a [`SessionGraphQuery`], forwarding all v5/v6 recall and windowing fields.
    pub fn into_query(self) -> SessionGraphQuery {
        let has_errors = self.has_errors;
        let file = self.file;
        let before_seq = self.before_seq;
        let mut q = SessionGraphQuery {
            operation: self.operation,
            mode: self.mode,
            query: self.query,
            session_id: self.session_id,
            seq: self.seq,
            around_seq: self.around_seq,
            start_seq: self.start_seq,
            end_seq: self.end_seq,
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
            since: self.after,
            until: self.before,
            kinds: self.kinds,
            dedupe_by_session: self.dedupe_by_session,
            max_snippet_chars: self.max_snippet_chars,
            force: self.force,
        };
        apply_v6_sessiongraph_fields(&mut q, has_errors, file, before_seq);
        q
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
    /// Target peer ID or configured alias (e.g. "dsh", "antigravity", "chatgpt", "claude" or alias "cc", "grok", "codebuddy_cn", "zcode" / "zc", "qoder" / "qodercli", "kimi" / "kimi-code", or "human" when replying directly to a human-initiated room message).
    pub peer_id: String,
    /// Session routing strategy. For repository/workspace tasks, avoid bare "auto": discover workspaces via `flock_list_sessions` or `flock_sessiongraph(operation="workspaces", source=...)` and pass {"kind":"new","title":"...","cwd":"/abs/workspace/path"} or {"kind":"existing","session_id":"..."}. Otherwise the target may open in a temporary/scratch workspace.
    #[serde(default)]
    pub session_strategy: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SendParams {
    /// Optional calling peer ID (defaults to ?peer= query or x-flock-peer header).
    #[serde(default)]
    pub from_peer: Option<String>,
    /// Optional calling session/conversation ID for reply routing.
    #[serde(default)]
    pub from_session: Option<String>,
    /// Optional room ID to continue an existing conversation thread.
    #[serde(default)]
    pub room_id: Option<String>,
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
    /// Maximum number of recent messages to return (default 50).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReportStatusParams {
    /// Peer ID reporting status (e.g. "antigravity", "dsh", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder", "kimi").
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
    /// Optional Flock room ID to long-poll for new replies from other peers (supported for all peers: Antigravity, DSH, Codex, Claude, Grok, CodeBuddy CN, ZCode, Qoder, and Kimi Code).
    #[serde(default)]
    pub room_id: Option<String>,
    /// Optional Goal ID to long-poll for Goal progress, task completions, attention/approval requests, or terminal completion across all peers.
    #[serde(default)]
    pub goal_id: Option<String>,
    /// Optional message ID anchor (typically `message_id` from `flock_send` or `wait_cursor` from `flock_goal(create)`) so fast replies arriving before `flock_wait_inbox` starts are never missed.
    #[serde(default)]
    pub after_message_id: Option<String>,
    /// Optional caller peer ID (defaults to `?peer=` query or `x-flock-peer` header). Used to exclude self-messages in room/goal waits or listen on a peer's pull-inbox.
    #[serde(default)]
    pub peer_id: Option<String>,
    /// Maximum seconds to wait for incoming messages (default 300 for Antigravity native mode, 55 for room/goal/pull-inbox mode; max 1800).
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
    Done,
    NeedsInput,
    Failed,
}

impl GoalReportStatusParam {
    fn into_task_status(self) -> GoalTaskStatus {
        match self {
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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalTaskInputParam {
    /// Short unique key within the goal (e.g. "db", "api", "ui"), used in blocked_by.
    pub key: String,
    /// Optional concise task title (defaults to `key` if omitted or empty).
    #[serde(default)]
    pub title: Option<String>,
    /// Detailed execution instruction for the assigned peer.
    pub instruction: String,
    /// Target peer ID or alias (e.g. "claude", "cc", "chatgpt", "dsh", "antigravity", "grok", "codebuddy_cn", "zcode", "qoder", "kimi").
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
    /// Goal ID (for "get" or "control").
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
    /// Worker report status (for "report"): "done", "needs_input", or "failed".
    #[serde(default)]
    pub status: Option<GoalReportStatusParam>,
    /// Concise delivery summary (for "report").
    #[serde(default)]
    pub summary: Option<String>,
    /// Clarification question (for "report" with status="needs_input").
    #[serde(default)]
    pub question: Option<String>,
}

#[tool_router]
impl FlockMcpServer {
    #[tool(description = "List all registered Flock peers, their online status, aliases, capabilities, inbound delivery mode (push_gui, push_cli, or pull_inbox), permissions, and global pause state.")]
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

    #[tool(description = "List known sessions/conversations (with Idle/Busy state) and known `workspaces` (including registered IDE/harness projects even before any session exists) for a given Flock peer ID or alias. `updated_at` is Unix seconds.")]
    pub async fn flock_list_sessions(
        &self,
        Parameters(params): Parameters<ListSessionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let canonical_peer_id = resolve_peer_token(&self.state, &params.peer_id);
        let run_state = match params.run_state.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

    #[tool(description = "Send a non-blocking message to one or more Flock peer targets (by peer ID or alias, or \"human\"). IMPORTANT for coding/repo tasks: call `flock_list_sessions` or `flock_sessiongraph(operation=\"workspaces\", source=...)` first and pass explicit `session_strategy: {\"kind\":\"new\",\"cwd\":\"/abs/path\"}` or `{\"kind\":\"existing\",\"session_id\":\"...\"}` (add `\"fallback_to_new\": true` on `existing` to auto-open a new session if an App-only target is idle without a listener) instead of bare \"auto\", otherwise the target may open in a temporary/scratch directory. Responses include `hints` when workspace info is missing.")]
    pub async fn flock_send(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SendParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let header_peer = caller_peer_from_ctx(&self.state, &ctx);
        let from_peer = params
            .from_peer
            .filter(|s| !s.trim().is_empty())
            .or(header_peer);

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

        let resp = validate_and_enqueue(
            &self.state,
            SendMessageRequest {
                from_peer,
                from_session: params.from_session,
                room_id: params.room_id,
                room_title: params.room_title,
                targets,
                content: params.content,
                reply_to: params.reply_to,
                attachments,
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
            .list_room_messages(&params.room_id, limit)
            .map_err(map_flock_err)?;
        json_result(json!({
            "room": room,
            "messages": messages,
        }))
    }

    #[tool(description = "Report current session run state (idle, busy, waiting_approval, offline) to Flock.")]
    pub async fn flock_report_status(
        &self,
        Parameters(params): Parameters<ReportStatusParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let run_state: RunState =
            serde_json::from_value(Value::String(params.run_state.clone())).map_err(|_| {
                ErrorData::invalid_params(
                    format!("invalid run_state '{}'; expected idle|busy|waiting_approval|offline", params.run_state),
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

    #[tool(description = "Query or index the cross-harness SessionGraph across local and connected remote Flock machines (dsh, antigravity, chatgpt, claude, grok, codebuddy, zcode, qoder, kimi, flock_rooms). Supports operations: recall (recommended L2 thin-card BM25+vector hybrid search), search (default; delegates to recall when mode='cards'), session, event, trace, timeline, workspaces (supports `source` & `workspace` filters and includes registered IDE/harness workspaces even before any session exists), status, touched, index, and optional `node` ('all', 'local', or remote hub prefix/ID). Recommended 3-tier retrieval workflow: (1) call operation='recall' first to get compact thin cards with `session_id` and (`startSeq`, `endSeq`); (2) call operation='session' with `around_seq` (or `start_seq`/`end_seq`), default `fold_tools=true`, and `max_chars` to read bounded local context; (3) only call operation='event' with `seq=eventSeq` when full unclipped tool logs are needed.")]
    pub async fn flock_sessiongraph(
        &self,
        Parameters(params): Parameters<SessionGraphParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let node = params.node.clone();
        let req = params.into_query();
        let res = self
            .state
            .federation
            .query_federated_sessiongraph(&self.state, req, node.as_deref())
            .await
            .map_err(map_sg_err)?;
        json_result(res)
    }

    #[tool(description = "Long-poll wait for incoming Flock messages or Goal progress. Supports ALL peers: pass `goal_id` (or `room_id` + optional `after_message_id`) to wait for Goal events or room replies (returns `status_snapshot` on timeout so long tasks can safely re-arm), omit both on Antigravity for native `session_id` background wakeup (300s default, up to 1800s), or omit on other peers for pull-inbox.")]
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

        let caller_peer = params
            .peer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| resolve_peer_token(&self.state, raw))
            .or_else(|| caller_peer_from_ctx(&self.state, &ctx));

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
                    .list_room_messages(&detail.goal.room_id, 5)
                    .unwrap_or_default();
                return json_result(json!({
                    "goal_id": detail.goal.id,
                    "room_id": detail.goal.room_id,
                    "peer_id": caller_peer,
                    "timed_out": false,
                    "messages": format_wait_messages(&recent),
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
            let messages = format_wait_messages(&res.messages);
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
            let res = self
                .state
                .hub_inbox
                .wait_room_messages(
                    &self.state.store,
                    room_id,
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
                crate::inbox::ack_consumed_room_deliveries(
                    &self.state,
                    peer_id,
                    params.session_id.as_deref(),
                    room_id,
                    &ids,
                )
                .await;
            }
            let messages = format_wait_messages(&res.messages);
            let mut payload = json!({
                "room_id": res.room_id,
                "peer_id": res.peer_id,
                "timed_out": res.timed_out,
                "messages": messages,
            });
            if res.timed_out {
                let snapshot = crate::inbox::build_room_wait_snapshot(
                    &self.state,
                    room_id,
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
            let messages = format_wait_messages(&res.messages);
            return json_result(json!({
                "peer_id": res.peer_id,
                "timed_out": res.timed_out,
                "messages": messages,
            }));
        }

        let adapter = self.state.antigravity_adapter();
        let session_id = match params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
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
        let messages = format_wait_messages(&resp.messages);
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

    #[tool(description = "List MCP servers and cached tool names/descriptions exposed to the calling harness through Flock's unified MCP gateway.")]
    pub async fn flock_mcp_list(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpListParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = caller_peer_from_ctx(&self.state, &ctx);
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

    #[tool(description = "Fetch the full inputSchema and description for a specific tool on a Flock-managed MCP server.")]
    pub async fn flock_mcp_schema(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpSchemaParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = caller_peer_from_ctx(&self.state, &ctx);
        let res = self
            .state
            .mcp_hub
            .get_tool_schema_for_peer(peer_id.as_deref(), &params.server, &params.tool)
            .await
            .map_err(map_flock_err)?;
        json_result(res)
    }

    #[tool(description = "Invoke a tool on a Flock-managed MCP server by server ID, tool name, and JSON arguments.")]
    pub async fn flock_mcp_call(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<McpCallParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let peer_id = caller_peer_from_ctx(&self.state, &ctx);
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
        json_result(res)
    }

    #[tool(description = "Manage multi-peer Goal DAGs (timestamps in Unix ms): operation='create' (submit DAG with blocked_by, optional parent_goal_id/parent_task_id, lock_key, verify_cmd), 'get'/'list' (inspect by goal_id/room_id with optional compact=true, or list summaries), 'report' (assigned worker reports done/needs_input/failed and gets a compact receipt), or 'control' (approve/skip_verify [human only], answer/retry/pause/resume/cancel [origin/parent-origin/human], or renew_lease [worker/origin/human]).")]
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
                let description = params
                    .description
                    .ok_or_else(|| ErrorData::invalid_params("create requires description", None))?;
                let workspace_path = params
                    .workspace_path
                    .ok_or_else(|| ErrorData::invalid_params("create requires workspace_path", None))?;
                let raw_tasks = params
                    .tasks
                    .ok_or_else(|| ErrorData::invalid_params("create requires tasks array", None))?;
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
                    .list_room_messages(&detail.goal.room_id, 1)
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
                                json!({
                                    "task_id": t.id,
                                    "key": t.key,
                                    "title": t.title,
                                    "status": t.status,
                                    "assignee_peer": t.assignee_peer,
                                    "question": t.question,
                                })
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
                let status = params
                    .status
                    .ok_or_else(|| ErrorData::invalid_params("report requires status", None))?
                    .into_task_status();
                let req = GoalTaskReportRequest {
                    status,
                    summary: params.summary,
                    question: params.question,
                    session_id: params.from_session,
                    from_peer: Some(caller.as_str().to_string()),
                };
                let detail =
                    crate::goal::handle_task_report(&self.state, &caller, task_id, req)
                        .await
                        .map_err(map_flock_err)?;
                let done_count = detail
                    .tasks
                    .iter()
                    .filter(|t| t.status == GoalTaskStatus::Done)
                    .count();
                let reported_task = detail.tasks.iter().find(|t| t.id == task_id);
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
                let detail =
                    crate::goal::handle_goal_control(&self.state, &caller, goal_id, req)
                        .await
                        .map_err(map_flock_err)?;
                json_result(serde_json::to_value(detail).unwrap_or(Value::Null))
            }
        }
    }

    #[tool(description = "Manage cross-machine workspace projections (isolated remote sandboxes with BLAKE3 content-addressed manifests, hard secret deny-list, backup-before-auto-apply, and storage GC): operation='preview' | 'seed' | 'status' | 'diff' | 'apply' | 'rollback' | 'storage' | 'cleanup'. Note: apply/rollback/cleanup require human/admin caller.")]
    async fn flock_workspace(
        &self,
        Parameters(params): Parameters<WorkspaceParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let is_admin_or_human = caller_peer_from_ctx(&self.state, &ctx)
            .as_deref()
            .is_none_or(|p| p.eq_ignore_ascii_case("human") || p.eq_ignore_ascii_case("admin"));
        let require_admin = || -> Result<(), ErrorData> {
            if is_admin_or_human {
                Ok(())
            } else {
                Err(ErrorData::invalid_params(
                    "this flock_workspace operation requires human/admin authorization",
                    Some(json!({ "code": "permission_denied" })),
                ))
            }
        };
        match params.operation {
            WorkspaceOperationParam::Preview => {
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
                    .ok_or_else(|| {
                        ErrorData::invalid_params("seed requires peer_hub_id", None)
                    })?;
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
                require_admin()?;
                let pid = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ErrorData::invalid_params("apply requires projection_id", None)
                    })?;
                let res = crate::workspace_sync::apply_origin_candidate_and_promote(
                    &self.state,
                    pid,
                )
                .await
                .map_err(map_flock_err)?;
                json_result(serde_json::to_value(res).unwrap_or(Value::Null))
            }
            WorkspaceOperationParam::Rollback => {
                require_admin()?;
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
                require_admin()?;
                let res = if let Some(pid) = params
                    .projection_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    crate::workspace_sync::delete_projection_and_gc(&self.state, pid)
                        .map_err(map_flock_err)?
                } else {
                    crate::workspace_sync::run_projection_gc(&self.state)
                        .map_err(map_flock_err)?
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
            json!({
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
            })
        })
        .collect();
    json!({
        "goal": detail.goal,
        "tasks": tasks,
        "recent_events_count": detail.recent_events.len(),
    })
}

#[tool_handler(
    name = "flock",
    instructions = "Flock multi-harness communication hub & unified MCP gateway. Use flock_roster (check inbound_mode: push_gui | push_cli | pull_inbox), flock_list_sessions, flock_send, flock_wait_inbox (supports goal_id, room_id + after_message_id, or Antigravity session_id; includes status_snapshot on timeout), flock_room_history, flock_report_status, flock_sessiongraph (for history lookup follow the 3-tier workflow: operation='recall' for L2 thin cards with session_id + startSeq/endSeq -> operation='session' with around_seq, default fold_tools=true & max_chars -> operation='event' with seq=eventSeq only when full tool logs are needed), flock_goal (create/get/report/control Goal DAGs), and flock_workspace (cross-machine workspace projection preview/seed/status/diff/apply/rollback/storage/cleanup) for multi-agent collaboration, and flock_mcp_list / flock_mcp_schema / flock_mcp_call to discover and call managed MCP tools."
)]
impl rmcp::ServerHandler for FlockMcpServer {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let started = std::time::Instant::now();
        let timestamp_ms = now_unix_ms();
        let tool_name = request.name.to_string();
        let caller_peer = caller_peer_from_ctx(&self.state, &context);
        let args_json = request
            .arguments
            .as_ref()
            .and_then(|map| serde_json::to_string(map).ok())
            .unwrap_or_default();

        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let res = Self::tool_router().call(tcc).await;

        let (ok, exit_code, output, error) = extract_mcp_tool_outcome(&res);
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

fn format_wait_messages(messages: &[flock_core::ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|m| {
            json!({
                "room_id": m.room_id,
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
    adapter: &flock_adapter_antigravity::AntigravityRuntimeAdapter,
) -> Option<String> {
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
    fn mcp_tool_schema_and_instructions_expose_recall_and_three_tier_workflow() {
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
        assert_eq!(v6_camel.file.as_deref(), Some("crates/flock-hub/src/routes.rs"));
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
        let instructions = info.instructions.as_deref().unwrap_or("");
        for needle in [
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
}
