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
    model::{CallToolResult, ContentBlock, ErrorCode},
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData, RoleServer,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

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
const SESSIONGRAPH_SOURCES: [&str; 10] = [
    "dsh",
    "antigravity",
    "chatgpt",
    "claude",
    "grok",
    "codebuddy",
    "zcode",
    "qoder",
    "kimi",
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
const MEMORY_MAX_LINES: usize = 200;
const MEMORY_MAX_BYTES: usize = 25_000;
const MEMORY_CONTEXT_MAX_TOKENS: usize = 1_000;
const DEFAULT_MEMORY_STALENESS_DAYS: u64 = 30;
const VAULT_INDEX_NAME: &str = "MEMORY.md";
static VAULT_LOCK: Mutex<()> = Mutex::new(());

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
    let (msg, category, code, http_status, retryable) = match err {
        SessionGraphError::InvalidRequest(msg) => (
            msg,
            "invalid_request",
            ErrorCode::INVALID_PARAMS,
            400,
            false,
        ),
        SessionGraphError::NotFound(msg) => (msg, "not_found", ErrorCode(-32004), 404, false),
        SessionGraphError::Corrupt(msg) => (msg, "corrupt", ErrorCode::INTERNAL_ERROR, 500, false),
        // Federation wraps remote failures in Io. Match explicit diagnostics only.
        SessionGraphError::Io(msg) => {
            let lower = msg.to_ascii_lowercase();
            let words = |word| {
                lower
                    .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                    .any(|part| part == word)
            };
            if lower.contains("permission denied")
                || words("permission_denied")
                || words("forbidden")
                || lower.contains("access denied")
            {
                (msg, "permission_denied", ErrorCode(-32003), 403, false)
            } else if words("timeout") || lower.contains("timed out") {
                (msg, "timeout", ErrorCode(-32008), 408, true)
            } else if words("unavailable") || lower.contains("connection refused") {
                (msg, "unavailable", ErrorCode(-32009), 503, true)
            } else {
                (msg, "io", ErrorCode::INTERNAL_ERROR, 500, false)
            }
        }
    };
    ErrorData::new(
        code,
        msg,
        Some(json!({
            "code": format!("SESSIONGRAPH_{}", category.to_ascii_uppercase()),
            "category": category,
            "http_status": http_status,
            "retryable": retryable,
        })),
    )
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
    /// Canonical source filter. Accepted aliases are codex→chatgpt, cc→claude, codebuddy_cn→codebuddy, zc→zcode, qodercli→qoder, kimi-code→kimi, and agy→antigravity.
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
    fn normalize_and_validate(&mut self) -> Result<(), ErrorData> {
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
    /// Index mode: cards (default, compact recall) or search (entry hits).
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
}

impl FlockMemoryParams {
    fn graph_params(&self) -> Result<Option<SessionGraphParams>, ErrorData> {
        let operation = match self.action {
            MemoryAction::Index => match self.mode.as_deref().unwrap_or("cards") {
                "search" => "search",
                "cards" => "recall",
                _ => return Err(sg_invalid("index mode must be search or cards")),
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

// Wave 3: share this adapter's DTOs, disk layout, ETags and write lock with
// memory_v2.rs and flock_sessiongraph::vault once both land on the same base.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MemoryVaultNote {
    id: String,
    scope: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    workspace: Option<String>,
    agent: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    draft: bool,
    updated_at: i64,
    #[serde(default = "default_staleness_days")]
    staleness_days: u64,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    etag: String,
    #[serde(skip)]
    path: PathBuf,
}

fn default_staleness_days() -> u64 {
    DEFAULT_MEMORY_STALENESS_DAYS
}

fn vault_root(state: &HubState) -> PathBuf {
    state.asset_paths.installer.flock_home.join("memory")
}

fn validate_memory_params(params: &FlockMemoryParams) -> Result<(), ErrorData> {
    validate_bounded("limit", params.limit, 1, 200)?;
    validate_bounded(
        "max_tokens",
        params.max_tokens,
        2,
        MEMORY_CONTEXT_MAX_TOKENS,
    )?;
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
            validate_memory_component(value, name)?;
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

fn validate_memory_component(value: &str, field: &str) -> Result<(), ErrorData> {
    let upper = value
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "AUX" | "PRN" | "NUL" | "CLOCK$")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.chars().all(|ch| ch.is_ascii_digit()))
        });
    if value.is_empty()
        || value.len() > 240
        || value.trim() != value
        || value.starts_with('.')
        || value.ends_with('.')
        || value.contains("..")
        || value
            .chars()
            .any(|ch| ch.is_control() || "/\\:<>\"|?*".contains(ch))
        || reserved
        || value.eq_ignore_ascii_case(VAULT_INDEX_NAME)
    {
        return Err(sg_invalid(format!("invalid memory {field} path component")));
    }
    Ok(())
}

fn memory_scope_dir(
    root: &Path,
    scope: &str,
    workspace: Option<&str>,
    agent: Option<&str>,
) -> PathBuf {
    match scope {
        "workspace" => root.join("workspaces").join(workspace.unwrap_or_default()),
        "agent" => root.join("agents").join(agent.unwrap_or_default()),
        other => root.join(other),
    }
}

fn memory_note_path(
    root: &Path,
    id: &str,
    scope: &str,
    workspace: Option<&str>,
    agent: Option<&str>,
) -> PathBuf {
    memory_scope_dir(root, scope, workspace, agent).join(format!("{id}.md"))
}

fn json_quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn render_memory_note(note: &MemoryVaultNote) -> String {
    let tags = serde_json::to_string(&note.tags).unwrap_or_else(|_| "[]".to_string());
    format!(
        "---\nid: {}\nscope: {}\ntype: {}\ntitle: {}\nworkspace: {}\nagent: {}\ntags: {}\ndraft: {}\nupdated_at: {}\nstaleness_days: {}\n---\n{}\n",
        json_quote(&note.id),
        json_quote(&note.scope),
        json_quote(&note.kind),
        json_quote(&note.title),
        note.workspace
            .as_deref()
            .map(json_quote)
            .unwrap_or_else(|| "null".to_string()),
        note.agent
            .as_deref()
            .map(json_quote)
            .unwrap_or_else(|| "null".to_string()),
        tags,
        note.draft,
        note.updated_at,
        note.staleness_days,
        note.content,
    )
}

fn memory_io(err: std::io::Error) -> ErrorData {
    ErrorData::internal_error(err.to_string(), Some(json!({"code": "MEMORY_IO"})))
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Also reject directory junctions.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

// Check each existing component before traversing or creating any directory.
fn vault_metadata(path: &Path) -> Result<Option<fs::Metadata>, ErrorData> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link(&meta) => {
            Err(sg_invalid("links are not allowed inside the memory vault"))
        }
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(memory_io(e)),
    }
}

fn atomic_write(root: &Path, path: &Path, bytes: &[u8]) -> Result<(), ErrorData> {
    let mut dir = root.to_path_buf();
    let relative = path
        .strip_prefix(root)
        .map_err(|_| sg_invalid("invalid vault path"))?;
    if vault_metadata(root)?.is_none() {
        fs::create_dir_all(root).map_err(memory_io)?;
    }
    for part in relative.parent().unwrap_or(Path::new("")).components() {
        let std::path::Component::Normal(name) = part else {
            return Err(sg_invalid("invalid vault directory"));
        };
        dir.push(name);
        if vault_metadata(&dir)?.is_none() {
            fs::create_dir(&dir).map_err(memory_io)?;
        }
    }
    vault_metadata(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(memory_io)?;
    tmp.write_all(bytes).map_err(memory_io)?;
    tmp.as_file().sync_all().map_err(memory_io)?;
    tmp.persist(path).map_err(|e| memory_io(e.error))?;
    Ok(())
}

fn parse_memory_note(root: &Path, path: &Path) -> Result<MemoryVaultNote, String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let normalized = raw.replace("\r\n", "\n");
    let (header, body) = normalized
        .strip_prefix("---\n")
        .and_then(|value| value.split_once("\n---\n"))
        .ok_or("missing YAML frontmatter delimiter")?;
    // The writer emits one JSON-compatible YAML scalar or flow sequence per line.
    let mut fields = serde_json::Map::new();
    for line in header.lines() {
        let (key, value) = line.split_once(':').ok_or("invalid frontmatter line")?;
        let value = value.trim();
        let parsed = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
        if fields.insert(key.trim().to_owned(), parsed).is_some() {
            return Err("duplicate frontmatter key".into());
        }
    }
    let mut note: MemoryVaultNote =
        serde_json::from_value(Value::Object(fields)).map_err(|_| "invalid memory frontmatter")?;
    if !MEMORY_SCOPES.contains(&note.scope.as_str())
        || !MEMORY_TYPES.contains(&note.kind.as_str())
        || (note.scope == "workspace") != note.workspace.is_some()
        || (note.scope == "agent") != note.agent.is_some()
        || memory_note_path(
            root,
            &note.id,
            &note.scope,
            note.workspace.as_deref(),
            note.agent.as_deref(),
        ) != path
    {
        return Err("note identity does not match its path or type".into());
    }
    for value in [Some(&note.id), note.workspace.as_ref(), note.agent.as_ref()]
        .into_iter()
        .flatten()
    {
        validate_memory_component(value, "note").map_err(|_| "invalid note path component")?;
    }
    note.content = body.strip_suffix('\n').unwrap_or(body).to_owned();
    note.etag = blake3::hash(raw.as_bytes()).to_hex().to_string();
    note.path = path.to_owned();
    Ok(note)
}

struct MemoryVault {
    notes: Vec<MemoryVaultNote>,
    memory_md: String,
    warnings: Vec<String>,
}

impl MemoryVault {
    fn load(root: &Path, days: Option<u64>) -> Result<Self, ErrorData> {
        let mut vault = Self {
            notes: vec![],
            memory_md: String::new(),
            warnings: vec![],
        };
        if vault_metadata(root)?.is_none() {
            return Ok(vault);
        }
        let index = root.join(VAULT_INDEX_NAME);
        if vault_metadata(&index)?.is_some() {
            vault.memory_md = fs::read_to_string(index).map_err(memory_io)?;
        }
        let now = now_unix_ms();
        let mut dirs = Vec::new();
        for name in ["global", "shared", "agents", "workspaces"] {
            let dir = root.join(name);
            if vault_metadata(&dir)?.is_none() {
                continue;
            }
            if matches!(name, "global" | "shared") {
                dirs.push(dir);
            } else {
                for entry in fs::read_dir(dir).map_err(memory_io)? {
                    let path = entry.map_err(memory_io)?.path();
                    if vault_metadata(&path)?.is_some_and(|meta| meta.is_dir()) {
                        dirs.push(path);
                    }
                }
            }
        }
        for dir in dirs {
            for entry in fs::read_dir(dir).map_err(memory_io)? {
                let path = entry.map_err(memory_io)?.path();
                if path.extension().is_none_or(|ext| ext != "md")
                    || !vault_metadata(&path)?.is_some_and(|meta| meta.is_file())
                {
                    continue;
                }
                match parse_memory_note(root, &path) {
                    Ok(mut note) => {
                        let age_ms = now.saturating_sub(note.updated_at).max(0) as u64;
                        note.stale = age_ms
                            > days
                                .unwrap_or(note.staleness_days)
                                .saturating_mul(86_400_000);
                        vault.notes.push(note);
                    }
                    Err(error) => vault.warnings.push(format!("{}: {error}", path.display())),
                }
            }
        }
        vault.sort();
        Ok(vault)
    }

    fn sort(&mut self) {
        self.notes.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.path.cmp(&b.path))
        });
    }

    // Hash the entire vault in deterministic order, independent of page, filter and age.
    fn etag(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        for note in &self.notes {
            hasher.update(note.etag.as_bytes());
        }
        hasher.update(self.memory_md.as_bytes());
        hasher.finalize().to_hex().to_string()
    }

    fn check_if_match(
        &self,
        expected: Option<&str>,
        target: Option<&Path>,
    ) -> Result<(), ErrorData> {
        let Some(value) = expected else { return Ok(()) };
        let value = value.trim();
        let tag = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(value);
        let current = target.and_then(|path| self.notes.iter().find(|note| note.path == path));
        if (value == "*" && (target.is_none() || current.is_some()))
            || tag == self.etag()
            || current.is_some_and(|note| tag == note.etag)
        {
            return Ok(());
        }
        Err(ErrorData::new(
            ErrorCode(-32010),
            "memory vault If-Match precondition failed",
            Some(
                json!({"code": "MEMORY_ETAG_MISMATCH", "category": "conflict",
                        "http_status": 409, "retryable": false}),
            ),
        ))
    }

    fn rebuild_index(&mut self, root: &Path, dry_run: bool) -> Result<(), ErrorData> {
        self.sort();
        self.memory_md.clear();
        for (i, note) in self.notes.iter().enumerate() {
            let name = note
                .path
                .strip_prefix(root)
                .expect("vault-relative note")
                .to_string_lossy()
                .replace('\\', "/");
            let title: String = note
                .title
                .chars()
                .take(240)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let label = if title.trim().is_empty() {
                &note.id
            } else {
                &title
            };
            let escaped = label
                .replace('\\', "\\\\")
                .replace('[', "\\[")
                .replace(']', "\\]");
            let line = format!("- [{escaped}](<{name}>) ({})\n", note.kind);
            if i == MEMORY_MAX_LINES || self.memory_md.len() + line.len() > MEMORY_MAX_BYTES {
                self.warnings
                    .push("MEMORY.md limit reached. Use vault_list for remaining notes.".into());
                break;
            }
            self.memory_md.push_str(&line);
        }
        if !dry_run {
            atomic_write(
                root,
                &root.join(VAULT_INDEX_NAME),
                self.memory_md.as_bytes(),
            )?;
        }
        Ok(())
    }

    fn response(&self, mut payload: Value) -> Value {
        let mut index = self.memory_md.as_str();
        let mut warnings = self.warnings.clone();
        if index.len() > MEMORY_MAX_BYTES || index.lines().count() > MEMORY_MAX_LINES {
            let end = index
                .split_inclusive('\n')
                .take(MEMORY_MAX_LINES)
                .map(str::len)
                .scan(0, |n, len| {
                    *n += len;
                    Some(*n)
                })
                .take_while(|n| *n <= MEMORY_MAX_BYTES)
                .last()
                .unwrap_or_default();
            index = &index[..end];
            warnings.push(
                "MEMORY.md exceeds the index limit. Run vault_consolidate to rebuild.".into(),
            );
        }
        payload["etag"] = json!(self.etag());
        payload["indexLines"] = json!(index.lines().count());
        payload["indexBytes"] = json!(index.len());
        payload["memory_md"] = json!(index);
        payload["warnings"] = json!(warnings);
        payload
    }
}

fn matches_note(note: &MemoryVaultNote, params: &FlockMemoryParams, query: &str) -> bool {
    params.scope.as_ref().is_none_or(|s| s == &note.scope)
        && params.kind.as_ref().is_none_or(|k| k == &note.kind)
        && params.id.as_ref().is_none_or(|id| id == &note.id)
        && params
            .workspace
            .as_ref()
            .is_none_or(|ws| Some(ws) == note.workspace.as_ref())
        && params
            .agent
            .as_ref()
            .is_none_or(|a| Some(a) == note.agent.as_ref())
        && (!params.stale_only.unwrap_or(false) || note.stale)
        && (query.is_empty()
            || [&note.id, &note.title, &note.content]
                .into_iter()
                .chain(note.tags.iter())
                .any(|v| v.to_lowercase().contains(query)))
}

fn run_vault_action(root: &Path, params: &FlockMemoryParams) -> Result<Value, ErrorData> {
    validate_memory_params(params)?;
    let _guard = VAULT_LOCK
        .lock()
        .map_err(|_| ErrorData::internal_error("memory vault lock unavailable", None))?;
    let mut vault = MemoryVault::load(root, params.staleness_days)?;
    let query = params.query.as_deref().unwrap_or_default().to_lowercase();
    match params.action {
        MemoryAction::Context | MemoryAction::VaultList => vault.snapshot(params, &query),
        MemoryAction::VaultSave | MemoryAction::VaultDelete => vault.write_note(root, params),
        MemoryAction::VaultConsolidate => vault.consolidate(root, params, &query),
        _ => Err(sg_invalid("expected a vault action")),
    }
}

impl MemoryVault {
    fn snapshot(&self, params: &FlockMemoryParams, query: &str) -> Result<Value, ErrorData> {
        let filtered: Vec<_> = self
            .notes
            .iter()
            .filter(|note| matches_note(note, params, query))
            .collect();
        let total = filtered.len();
        let stale = filtered.iter().any(|note| note.stale);
        let offset = params.offset.unwrap_or_default();
        let page: Vec<_> = filtered
            .into_iter()
            .skip(offset)
            .take(params.limit.unwrap_or(200))
            .collect();
        let end = offset.saturating_add(page.len());
        if params.action == MemoryAction::Context {
            return memory_context_response(
                &page,
                end < total,
                params.max_tokens.unwrap_or(MEMORY_CONTEXT_MAX_TOKENS),
            );
        }
        Ok(self.response(json!({
            "notes": page, "total": total,
            "staleness_days": params.staleness_days.unwrap_or(DEFAULT_MEMORY_STALENESS_DAYS),
            "stale": stale, "hasMore": end < total, "nextOffset": (end < total).then_some(end),
        })))
    }

    fn write_note(&mut self, root: &Path, params: &FlockMemoryParams) -> Result<Value, ErrorData> {
        let id = params
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let scope = params.scope.as_deref().unwrap_or("global");
        let path = memory_note_path(
            root,
            &id,
            scope,
            params.workspace.as_deref(),
            params.agent.as_deref(),
        );
        self.check_if_match(params.if_match.as_deref(), Some(&path))?;
        let existing = self.notes.iter().position(|note| note.path == path);
        let response = if params.action == MemoryAction::VaultDelete {
            let index = existing.ok_or_else(|| {
                ErrorData::new(
                    ErrorCode(-32004),
                    "memory note not found in this scope",
                    Some(json!({
                        "code": "MEMORY_NOT_FOUND", "category": "not_found",
                        "http_status": 404, "retryable": false,
                    })),
                )
            })?;
            fs::remove_file(&path).map_err(memory_io)?;
            self.notes.remove(index);
            json!({"deleted": true, "id": id})
        } else {
            if existing.is_none() && vault_metadata(&path)?.is_some() {
                return Err(sg_invalid(
                    "cannot replace an unreadable or differently named note",
                ));
            }
            let mut tags = params.tags.clone().unwrap_or_default();
            tags.sort();
            tags.dedup();
            let mut note = MemoryVaultNote {
                id,
                scope: scope.to_owned(),
                kind: params.kind.clone().expect("validated type"),
                title: params.title.clone().unwrap_or_default(),
                content: params
                    .content
                    .as_deref()
                    .expect("validated content")
                    .replace("\r\n", "\n"),
                workspace: params.workspace.clone(),
                agent: params.agent.clone(),
                tags,
                draft: params.draft.unwrap_or(false),
                updated_at: now_unix_ms(),
                staleness_days: params
                    .staleness_days
                    .unwrap_or(DEFAULT_MEMORY_STALENESS_DAYS),
                stale: false,
                etag: String::new(),
                path,
            };
            let rendered = render_memory_note(&note);
            if scope == "shared" {
                let lower = rendered.to_ascii_lowercase().replace(['_', '-'], " ");
                if [
                    "private key",
                    "password",
                    "access token",
                    "api key",
                    "authorization:",
                ]
                .iter()
                .any(|term| lower.contains(term))
                {
                    return Err(sg_invalid("remove sensitive fields before sharing a note"));
                }
            }
            note.etag = blake3::hash(rendered.as_bytes()).to_hex().to_string();
            atomic_write(root, &note.path, rendered.as_bytes())?;
            let result = json!({"note": note});
            if let Some(i) = existing {
                self.notes[i] = note;
            } else {
                self.notes.push(note);
            }
            result
        };
        self.rebuild_index(root, false)?;
        Ok(self.response(response))
    }

    fn consolidate(
        &mut self,
        root: &Path,
        params: &FlockMemoryParams,
        query: &str,
    ) -> Result<Value, ErrorData> {
        self.check_if_match(params.if_match.as_deref(), None)?;
        let dry_run = params.dry_run.unwrap_or(false);
        let original_etag = self.etag();
        let mut seen = BTreeSet::new();
        let mut remove = BTreeSet::new();
        let mut scanned = 0;
        let mut stale_count = 0;
        // Newest first. Never merge notes across scopes, workspaces, agents or draft states.
        for note in &self.notes {
            if !matches_note(note, params, query) {
                continue;
            }
            scanned += 1;
            if params.prune_stale.unwrap_or(false) && note.draft && note.stale {
                stale_count += 1;
            } else if seen.insert((
                note.path.parent(),
                &note.kind,
                &note.title,
                &note.content,
                &note.tags,
                note.draft,
                note.staleness_days,
            )) {
                continue;
            }
            remove.insert(note.path.clone());
        }
        if !dry_run {
            for path in &remove {
                fs::remove_file(path).map_err(memory_io)?;
            }
        }
        self.notes.retain(|note| !remove.contains(&note.path));
        self.rebuild_index(root, dry_run)?;
        let mut result = self.response(json!({
            "dry_run": dry_run, "scanned": scanned, "duplicates": remove.len() - stale_count,
            "would_remove": remove.iter().filter_map(|p| p.strip_prefix(root).ok()).collect::<Vec<_>>(),
            "removed": if dry_run { 0 } else { remove.len() },
            "stale_removed": if dry_run { 0 } else { stale_count }
        }));
        if dry_run {
            result["etag"] = json!(original_etag);
        }
        Ok(result)
    }
}

// One token per UTF-8 byte is a conservative upper bound for byte-level tokenizers.
// Include escaped text, note IDs, whitespace and the counters in the exact MCP payload.
fn memory_context_response(
    notes: &[&MemoryVaultNote],
    more: bool,
    max_tokens: usize,
) -> Result<Value, ErrorData> {
    let mut response = json!({"context": "", "noteIds": [], "tokens": 0, "truncated": more});
    let measure = |value: &mut Value| -> Result<usize, ErrorData> {
        loop {
            let bytes = serde_json::to_vec_pretty(value)
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?
                .len();
            if value["tokens"] == bytes {
                return Ok(bytes);
            }
            value["tokens"] = json!(bytes);
        }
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
        let start = context.len();
        ids.push(&note.id);
        if !context.is_empty() {
            context.push('\n');
        }
        context.push_str(&format!("[{}/{}] ", note.scope, note.kind));
        if !note.title.is_empty() {
            context.extend(note.title.chars().take(max_tokens));
            context.push_str(": ");
        }
        context.extend(note.content.chars().take(max_tokens + 1));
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
        let (mut lo, mut hi) = (0, ends.len());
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

    #[tool(description = "Query or index SessionGraph. L1 recall returns compact BM25 + vector cards (sessionId, startSeq, endSeq). Default search returns entry hits, mode=cards delegates to recall. L2 timeline orders sessions. L3 session uses session_id and around_seq or start_seq/end_seq with fold_tools=true and bounded max_chars. L4 event with seq=eventSeq reveals exact evidence. trace follows lineage, touched lists files, workspaces includes registered projects, status inspects the index, and index refreshes it. node defaults to local, all explicitly fans out, or select a hub ID/prefix.")]
    pub async fn flock_sessiongraph(
        &self,
        Parameters(mut params): Parameters<SessionGraphParams>,
    ) -> Result<CallToolResult, ErrorData> {
        params.normalize_and_validate()?;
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
        description = "Progressive retrieval: L1 index (cards or search), L2 timeline, L3 details (folded tools), L4 evidence (event with optional windows). Load context for a new session within 1000 tokens. Manage local Markdown notes under <flock_home>/memory/ with vault_list, vault_save, vault_delete and vault_consolidate. Use if_match for conditional writes and dry_run=true to preview consolidation."
    )]
    pub async fn flock_memory(
        &self,
        Parameters(params): Parameters<FlockMemoryParams>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(graph) = params.graph_params()? {
            return self.flock_sessiongraph(Parameters(graph)).await;
        }
        let root = vault_root(&self.state);
        let value = tokio::task::spawn_blocking(move || run_vault_action(&root, &params))
            .await
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))??;
        json_result(value)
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
    instructions = "Flock multi-harness communication hub & unified MCP gateway. Use flock_roster (check inbound_mode: push_gui | push_cli | pull_inbox), flock_list_sessions, flock_send, flock_wait_inbox (goal_id, room_id + after_message_id, or Antigravity session_id, includes status_snapshot on timeout), flock_room_history and flock_report_status. Start a new session with flock_memory(action='context'). Use claude-mem style progressive retrieval with flock_memory actions or flock_sessiongraph operations: L1 index/recall (sessionId + startSeq/endSeq) → L2 timeline → L3 details/session (session_id, around_seq or start_seq/end_seq, fold_tools=true, max_chars) → L4 evidence/event with seq=eventSeq only for exact evidence. Use node=all explicitly to include remote machines. Manage local Markdown notes via vault_list, vault_save, vault_delete and vault_consolidate (preview with dry_run=true). Use flock_goal (create/get/report/control Goal DAGs), flock_workspace (cross-machine projection preview/seed/status/diff/apply/rollback/storage/cleanup), and flock_mcp_list / flock_mcp_schema / flock_mcp_call for managed tools."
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
        let res = Self::tool_router().call(tcc).await.map_err(|err| {
            // Include deserialization failures (negative unsigned values, explicit null, etc.).
            if tool_name == "flock_sessiongraph"
                && err.code == ErrorCode::INVALID_PARAMS
                && err.data.is_none()
            {
                sg_invalid(err.message)
            } else {
                err
            }
        });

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
        params.normalize_and_validate()?;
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

    async fn memory(server: &FlockMcpServer, args: Value) -> Value {
        let result = server
            .flock_memory(Parameters(memory_params(args)))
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
            .flock_sessiongraph(Parameters(invalid))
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
                    .flock_memory(Parameters(memory_params(args)))
                    .await
                    .is_err()
            );
        }
    }

    fn vault(root: &Path, args: Value) -> Result<Value, ErrorData> {
        run_vault_action(root, &memory_params(args))
    }

    #[tokio::test]
    async fn vault_round_trips_all_scopes_and_types_under_flock_home() {
        let home = tempfile::tempdir().unwrap();
        let mut state = HubState::new(flock_store::FlockStore::open_in_memory().unwrap());
        Arc::get_mut(&mut state)
            .unwrap()
            .asset_paths
            .installer
            .flock_home = home.path().into();
        let root = home.path().join("memory");
        assert_eq!(vault_root(&state), root);
        let server = FlockMcpServer::new(state);
        let content = "标题 🐦\n---\nid: body\nscope: body\n  ";
        for (scope, kind, subdir) in [
            ("global", "user", "global"),
            ("workspace", "project", "workspaces/demo"),
            ("agent", "feedback", "agents/editor"),
            ("shared", "reference", "shared"),
        ] {
            let args = json!({"action":"vault_save","scope":scope,"type":kind,"id":"brief",
                "workspace":(scope=="workspace").then_some("demo"),"agent":(scope=="agent").then_some("editor"),
                "title":"Notes: \"one\"\nnext", "body":content, "tags":["z","a","z"]});
            let saved = memory(&server, args).await;
            for field in [
                "note",
                "etag",
                "indexLines",
                "indexBytes",
                "memory_md",
                "warnings",
            ] {
                assert!(saved.get(field).is_some(), "{field}");
            }
            let path = root.join(subdir).join("brief.md");
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.starts_with(&format!(
                "---\nid: \"brief\"\nscope: \"{scope}\"\ntype: \"{kind}\"\n"
            )));
            assert!(text.contains("tags: [\"a\",\"z\"]\n"));
            let note = parse_memory_note(&root, &path).unwrap();
            assert_eq!(text, render_memory_note(&note));
            assert_eq!(note.content, content);
            assert_eq!(saved["note"], json!(note));
            assert_eq!(
                saved["memory_md"],
                fs::read_to_string(root.join("MEMORY.md")).unwrap()
            );
        }
        let snapshot = memory(&server, json!({"action":"vault_list"})).await;
        for field in [
            "notes",
            "total",
            "etag",
            "indexLines",
            "indexBytes",
            "staleness_days",
            "stale",
            "memory_md",
            "warnings",
        ] {
            assert!(snapshot.get(field).is_some(), "{field}");
        }
        assert_eq!(snapshot["total"], 4);
        assert_eq!(snapshot["indexLines"], 4);
        assert_eq!(snapshot["warnings"], json!([]));
        let preview = memory(
            &server,
            json!({"action":"vault_consolidate","dry_run":true}),
        )
        .await;
        assert_eq!(preview["duplicates"], 0);
        let context = memory(
            &server,
            json!({"action":"context","scope":"workspace","workspace":"demo"}),
        )
        .await;
        assert!(context["context"].as_str().unwrap().contains("标题 🐦"));
        let deleted = memory(
            &server,
            json!({"action":"vault_delete","scope":"agent","agent":"editor","id":"brief"}),
        )
        .await;
        assert_eq!(deleted["deleted"], true);
        assert!(!root.join("agents/editor/brief.md").exists());
        assert!(root.join("global/brief.md").is_file());
        assert_eq!(deleted["indexLines"], 3);
    }

    #[test]
    fn conditional_writes_use_the_whole_snapshot_or_target_note_etag() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let first = vault(
            root,
            json!({"action":"vault_save","id":"one","type":"user","content":"first"}),
        )
        .unwrap();
        let second = vault(
            root,
            json!({"action":"vault_save","id":"two","type":"user","content":"second",
            "if_match":first["etag"]}),
        )
        .unwrap();
        let filtered = vault(root, json!({"action":"vault_list","limit":1,"offset":1})).unwrap();
        assert_eq!(filtered["etag"], second["etag"]);
        let update = vault(
            root,
            json!({"action":"vault_save","id":"one","type":"user","content":"changed",
            "If-Match":first["note"]["etag"].to_string()}),
        )
        .unwrap();
        let before = fs::read(root.join("global/one.md")).unwrap();
        for args in [
            json!({"action":"vault_save","id":"one","type":"user","content":"oops","ifMatch":filtered["etag"]}),
            json!({"action":"vault_delete","id":"one","if_match":first["note"]["etag"]}),
            json!({"action":"vault_consolidate","if_match":first["etag"]}),
            json!({"action":"vault_save","id":"missing","type":"user","content":"oops","if_match":"*"}),
        ] {
            let err = vault(root, args).unwrap_err();
            assert_eq!(err.code, ErrorCode(-32010));
            assert_eq!(err.data.unwrap()["code"], "MEMORY_ETAG_MISMATCH");
        }
        assert_eq!(before, fs::read(root.join("global/one.md")).unwrap());
        let deleted = vault(
            root,
            json!({"action":"vault_delete","id":"one","if_match":update["etag"]}),
        )
        .unwrap();
        assert_eq!(deleted["indexLines"], 1);
        assert_eq!(
            deleted["etag"],
            vault(root, json!({"action":"vault_list"})).unwrap()["etag"]
        );
        assert_eq!(
            vault(root, json!({"action":"vault_delete","id":"one"}))
                .unwrap_err()
                .code,
            ErrorCode(-32004)
        );
    }

    #[test]
    fn dry_run_does_not_create_or_modify_files_and_previews_stale_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let root = &dir.path().join("memory");
        let preview_args = json!({"action":"vault_consolidate","dry_run":true,"prune_stale":true});
        vault(root, preview_args.clone()).unwrap();
        assert!(!root.exists());
        for id in ["alpha", "beta", "draft"] {
            vault(root,json!({"action":"vault_save","id":id,"type":"project","content":"same","draft":id=="draft"})).unwrap();
        }
        let path = root.join("global/draft.md");
        let mut draft = parse_memory_note(root, &path).unwrap();
        draft.updated_at = now_unix_ms() - 2 * 86_400_000;
        fs::write(&path, render_memory_note(&draft)).unwrap();
        fs::write(root.join("global/other.md"), "no header").unwrap();
        let list = vault(
            root,
            json!({"action":"vault_list","staleness_days":1,"staleOnly":true}),
        )
        .unwrap();
        assert_eq!(list["total"], 1);
        assert_eq!(list["notes"][0]["id"], "draft");
        assert_eq!(list["stale"], true);
        assert_eq!(list["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(
            vault(root, preview_args.clone()).unwrap()["would_remove"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let index = root.join("MEMORY.md");
        let previous = fs::read(&index).unwrap();
        let mut args = preview_args;
        args["staleness_days"] = json!(1);
        let preview = vault(root, args.clone()).unwrap();
        assert_eq!(preview["would_remove"].as_array().unwrap().len(), 2);
        assert_eq!(preview["duplicates"], 1);
        assert_eq!(preview["removed"], 0);
        assert_eq!(preview["stale_removed"], 0);
        assert_eq!(preview["indexLines"], 1);
        assert_eq!(fs::read(&index).unwrap(), previous);
        assert!(path.exists());
        assert_eq!(fs::read_dir(root.join("global")).unwrap().count(), 4);
        args["dry_run"] = json!(false);
        args["if_match"] = preview["etag"].clone();
        let result = vault(root, args).unwrap();
        assert_eq!(result["removed"], 2);
        assert_eq!(result["stale_removed"], 1);
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(index).unwrap(), preview["memory_md"]);
        assert!(root.join("global/other.md").is_file());
    }

    #[test]
    fn memory_index_caps_complete_lines_and_utf8_bytes_independently() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        vault(
            root,
            json!({"action":"vault_save","id":"base","type":"reference","content":"note"}),
        )
        .unwrap();
        let mut data = MemoryVault::load(root, None).unwrap();
        let base = data.notes.pop().unwrap();
        for title in ["short".to_owned(), "中文📚\n".repeat(80)] {
            data.notes = (0..240)
                .map(|i| MemoryVaultNote {
                    title: title.clone(),
                    path: root.join(format!("global/{i}.md")),
                    ..base.clone()
                })
                .collect();
            data.rebuild_index(root, false).unwrap();
            let text = fs::read_to_string(root.join(VAULT_INDEX_NAME)).unwrap();
            assert_eq!(text, data.memory_md);
            assert!(text.len() <= 25_000 && text.lines().count() <= 200);
            assert!(text.ends_with("(reference)\n"));
            if title == "short" {
                assert_eq!(text.lines().count(), 200);
            } else {
                assert!(text.len() > 24_000 && text.lines().count() < 200);
            }
        }
        fs::write(root.join(VAULT_INDEX_NAME), "文📚".repeat(5000)).unwrap();
        let list = vault(root, json!({"action":"vault_list"})).unwrap();
        assert!(list["indexBytes"].as_u64().unwrap() <= 25_000);
        assert!(!list["warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn context_counts_the_pretty_mcp_payload_including_escapes_and_multibyte_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let body = "中文📚🐦\n\"escaped\"\\ ".repeat(500);
        vault(
            root,
            json!({"action":"vault_save","id":"summary","type":"feedback","content":body}),
        )
        .unwrap();
        for limit in [None, Some(1000), Some(323), Some(160)] {
            let response = vault(root, json!({"action":"context","max_tokens":limit})).unwrap();
            let result = json_result(response.clone()).unwrap();
            let actual = &result.content[0].as_text().unwrap().text;
            assert!(actual.len() <= limit.unwrap_or(1000));
            assert_eq!(response["tokens"], actual.len());
            assert_eq!(response["truncated"], true);
            let text = response["context"].as_str().unwrap();
            assert!(text.contains("中文📚"));
            assert!(text.ends_with('…') && !text.contains('�'));
        }
        for budget in [2, 20, 50, 64, 90] {
            let value = vault(root, json!({"action":"context","max_tokens":budget})).unwrap();
            assert!(serde_json::to_vec_pretty(&value).unwrap().len() <= budget);
        }
        for invalid in [0, 1, 1001] {
            assert!(vault(root, json!({"action":"context","max_tokens":invalid})).is_err());
        }
    }

    #[test]
    fn invalid_note_components_and_missing_fields_never_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = &dir.path().join("memory");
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
                vault(
                    root,
                    json!({"action":"vault_save","id":id,"type":"project","content":"text"})
                )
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
        ] {
            assert!(vault(root, input).is_err());
        }
        assert!(!root.exists());
    }

    #[test]
    fn concurrent_writers_cannot_both_replace_the_same_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let original = vault(
            root,
            json!({"action":"vault_save","type":"user","id":"shared-id","content":"original"}),
        )
        .unwrap();
        let barrier = std::sync::Barrier::new(2);
        let save = |content| {
            barrier.wait();
            vault(
                root,
                json!({"action":"vault_save","type":"user","id":"shared-id","content":content,
                "if_match":original["etag"]}),
            )
        };
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| save("first writer"));
            let b = scope.spawn(|| save("second writer"));
            (a.join().unwrap(), b.join().unwrap())
        });
        let (winner, conflict) = match (a, b) {
            (Ok(saved), Err(error)) | (Err(error), Ok(saved)) => (saved, error),
            _ => panic!("expected one save and one conflict"),
        };
        assert_eq!(conflict.code, ErrorCode(-32010));
        let state = vault(root, json!({"action":"vault_list"})).unwrap();
        assert_eq!(state["notes"][0], winner["note"]);
        assert_eq!(state["etag"], winner["etag"]);
        assert_eq!(fs::read_dir(root.join("global")).unwrap().count(), 1);
    }
}
