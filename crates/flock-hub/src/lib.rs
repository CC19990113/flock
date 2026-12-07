pub mod antigravity;
pub mod auth;
pub mod cli_runner;
pub mod error;
pub mod mcp;
pub mod mcp_hub;
pub mod queue;
pub mod routes;
pub mod state;
pub mod ws;

use axum::{
    extract::Request,
    http::{header::ACCEPT, HeaderValue, Method},
    middleware::{self, Next},
    response::Response,
    routing::{get, patch, post, put},
    Router,
};
use std::sync::Arc;
use tokio::net::TcpListener;

pub use cli_runner::{
    is_cli_harness, sessiongraph_source_for_harness, CliHarnessTemplate, CliInvocationMode,
    CliRunOutput, CliRunRequest, CliRunner,
};
pub use mcp_hub::McpHubRuntime;
pub use queue::spawn_queue_worker;
pub use state::{HarnessManager, HubState, LiveHarnessManager};

/// Ensures simple HTTP MCP clients (e.g. curl without `Accept: application/json, text/event-stream`)
/// still satisfy rmcp StreamableHttpService's strict Accept check on POST.
async fn normalize_mcp_accept_header(mut req: Request, next: Next) -> Response {
    if req.method() == Method::POST {
        let needs_rewrite = match req.headers().get(ACCEPT).and_then(|v| v.to_str().ok()) {
            None => true,
            Some(v) => {
                let lower = v.to_ascii_lowercase();
                lower.contains("*/*")
                    || !(lower.contains("application/json") && lower.contains("text/event-stream"))
            }
        };
        if needs_rewrite {
            req.headers_mut().insert(
                ACCEPT,
                HeaderValue::from_static("application/json, text/event-stream"),
            );
        }
    }
    next.run(req).await
}

pub fn build_router(state: Arc<HubState>) -> Router {
    let mcp_service = mcp::build_mcp_service(Arc::clone(&state));
    let mcp_router = Router::new()
        .route_service("/mcp", mcp_service)
        .layer(middleware::from_fn(normalize_mcp_accept_header));

    let cors = auth::build_cors_layer();

    Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/api/v1/status", get(routes::status))
        .route("/api/v1/peers", get(routes::list_peers))
        .route(
            "/api/v1/peers/{id}",
            put(routes::upsert_peer).delete(routes::delete_peer),
        )
        .route("/api/v1/peers/{id}/sessions", get(routes::list_peer_sessions))
        .route("/api/v1/rooms", get(routes::list_rooms))
        .route(
            "/api/v1/rooms/{id}",
            patch(routes::update_room).delete(routes::delete_room),
        )
        .route(
            "/api/v1/rooms/{id}/messages",
            get(routes::get_room_messages).post(routes::post_room_message),
        )
        .route(
            "/api/v1/rooms/{id}/messages/{message_id}/work-record",
            get(routes::get_message_work_record),
        )
        .route("/api/v1/messages", post(routes::post_message))
        .route("/api/v1/messages/search", get(routes::search_messages))
        .route("/api/v1/deliveries", get(routes::list_deliveries))
        .route("/api/v1/deliveries/{id}/cancel", post(routes::cancel_delivery))
        .route("/api/v1/deliveries/{id}/retry", post(routes::retry_delivery))
        .route("/api/v1/sessiongraph/query", post(routes::sessiongraph_query))
        .route("/api/v1/sessiongraph/status", get(routes::sessiongraph_status))
        .route("/api/v1/sessiongraph/setup", get(routes::sessiongraph_setup))
        .route(
            "/api/v1/sessiongraph/discover",
            get(routes::sessiongraph_discover),
        )
        .route("/api/v1/sessiongraph/sync", post(routes::sessiongraph_sync))
        .route(
            "/api/v1/sessiongraph/sync-status",
            get(routes::sessiongraph_sync_status),
        )
        .route("/api/v1/control/pause", post(routes::control_pause))
        .route("/api/v1/control/resume", post(routes::control_resume))
        .route("/api/v1/harnesses", get(routes::harnesses_detect))
        .route("/api/v1/harnesses/apply", post(routes::harnesses_apply))
        .route(
            "/api/v1/harnesses/rollback",
            post(routes::harnesses_rollback),
        )
        .route("/api/v1/harnesses/doctor", get(routes::harnesses_doctor))
        .route("/api/v1/mcp/overview", get(routes::mcp_overview))
        .route("/api/v1/mcp/servers", post(routes::mcp_upsert_server))
        .route(
            "/api/v1/mcp/servers/{id}",
            axum::routing::delete(routes::mcp_delete_server),
        )
        .route("/api/v1/mcp/servers/{id}/peers", put(routes::mcp_set_peers))
        .route(
            "/api/v1/mcp/servers/{id}/refresh",
            post(routes::mcp_refresh_server),
        )
        .route(
            "/api/v1/mcp/servers/{id}/disconnect",
            post(routes::mcp_disconnect_server),
        )
        .route("/api/v1/mcp/adopt", post(routes::mcp_adopt))
        .route("/api/v1/mcp/rollback", post(routes::mcp_rollback))
        .route("/api/v1/mcp/tools/list", post(routes::mcp_tools_list))
        .route("/api/v1/mcp/tools/schema", post(routes::mcp_tools_schema))
        .route("/api/v1/mcp/tools/call", post(routes::mcp_tools_call))
        .route("/api/v1/skills/overview", get(routes::skills_overview))
        .route(
            "/api/v1/skills/{id}/content",
            get(routes::skill_read_content),
        )
        .route("/api/v1/skills", post(routes::skill_upsert))
        .route("/api/v1/skills/import", post(routes::skill_import))
        .route(
            "/api/v1/skills/{id}",
            axum::routing::delete(routes::skill_delete),
        )
        .route("/api/v1/skills/{id}/peers", put(routes::skill_set_peers))
        .route("/api/v1/skills/adopt", post(routes::skill_adopt))
        .route("/api/v1/skills/rollback", post(routes::skill_rollback))
        .route(
            "/api/v1/assets/sources",
            get(routes::assets_list_sources).post(routes::assets_add_source),
        )
        .route(
            "/api/v1/assets/sources/{kind}/{id}",
            axum::routing::delete(routes::assets_remove_source),
        )
        .route(
            "/api/v1/adapters/antigravity/register-env",
            post(routes::register_antigravity_env),
        )
        .route(
            "/api/v1/adapters/antigravity/wait-inbox",
            get(routes::wait_antigravity_inbox),
        )
        .route("/ws/adapter/{peer_id}", get(ws::ws_adapter_handler))
        .route("/ws/ui", get(ws::ws_ui_handler))
        .with_state(Arc::clone(&state))
        .merge(mcp_router)
        .layer(middleware::from_fn_with_state(
            state,
            auth::bearer_auth_middleware,
        ))
        .layer(cors)
        .layer(middleware::from_fn(auth::host_origin_middleware))
}

pub async fn serve(listener: TcpListener, state: Arc<HubState>) -> std::io::Result<()> {
    spawn_queue_worker(Arc::clone(&state));
    let router = build_router(state);
    axum::serve(listener, router).await
}
