use crate::queue::validate_and_enqueue;
use crate::state::HubState;
use flock_core::{
    now_unix_secs, Attachment, RunState, SendMessageRequest, SessionRef, SessionStrategy,
    TargetRoute, WsUiEvent,
};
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

pub fn build_mcp_service(
    state: Arc<HubState>,
) -> StreamableHttpService<FlockMcpServer, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_json_response(true)
        .with_legacy_session_mode(true);
    StreamableHttpService::new(
        move || Ok(FlockMcpServer::new(Arc::clone(&state))),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

fn caller_peer_from_ctx(ctx: &RequestContext<RoleServer>) -> Option<String> {
    let parts = ctx.extensions.get::<http::request::Parts>()?;
    if let Some(hdr) = parts
        .headers
        .get("x-flock-peer")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = hdr.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(query) = parts.uri.query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "peer" && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

fn json_result(val: Value) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string_pretty(&val)
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn map_flock_err(err: flock_core::FlockError) -> ErrorData {
    match err {
        flock_core::FlockError::InvalidRequest(msg) => ErrorData::invalid_params(msg, None),
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    /// Target peer ID (e.g. "dsh" or "antigravity").
    pub peer_id: String,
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
    /// Target peer ID (e.g. "dsh" or "antigravity").
    pub peer_id: String,
    /// Session routing strategy: "auto", {"kind":"auto"}, {"kind":"new","title":"...","cwd":"..."}, or {"kind":"existing","session_id":"..."}.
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
    /// Peer ID reporting status (e.g. "antigravity", "dsh").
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

#[tool_router]
impl FlockMcpServer {
    #[tool(description = "List all registered Flock peers, their online status, capabilities, permissions, and global pause state.")]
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

    #[tool(description = "List known sessions/conversations and their Idle/Busy state for a given Flock peer.")]
    pub async fn flock_list_sessions(
        &self,
        Parameters(params): Parameters<ListSessionsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let sessions = self
            .state
            .list_sessions_for_peer(&params.peer_id)
            .await
            .map_err(map_flock_err)?;
        json_result(json!({
            "peer_id": params.peer_id,
            "sessions": sessions,
        }))
    }

    #[tool(description = "Send a non-blocking message to one or more Flock peer targets. Enforces permissions, hop limit, echo guard, and Busy-Aware Idle debounce delivery.")]
    pub async fn flock_send(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(params): Parameters<SendParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let header_peer = caller_peer_from_ctx(&ctx);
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

        let session = SessionRef {
            peer_id: params.peer_id.clone(),
            session_id: params.session_id.clone(),
            title: params.title,
            workspace_path: params.workspace_path,
            run_state,
            updated_at: now_unix_secs(),
            summary: params.summary,
        };
        self.state
            .store
            .upsert_session(&session)
            .map_err(map_flock_err)?;
        let stored = self
            .state
            .store
            .get_session(&params.peer_id, &params.session_id)
            .map_err(map_flock_err)?
            .unwrap_or(session);
        self.state
            .broadcast_ui(WsUiEvent::SessionUpdated(stored.clone()));
        self.state.broadcast_peer_update(&params.peer_id).await;
        self.state.queue_notify.notify_one();

        json_result(json!({
            "ok": true,
            "session": stored,
        }))
    }
}

#[tool_handler(
    name = "flock",
    instructions = "Flock multi-harness communication hub. Use flock_roster, flock_list_sessions, flock_send, flock_room_history, and flock_report_status to collaborate across harnesses."
)]
impl rmcp::ServerHandler for FlockMcpServer {}
