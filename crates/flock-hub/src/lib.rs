pub mod approvals;
pub mod auth;
pub mod error;
pub mod federation;
pub mod federation_iroh;
mod federation_relay;
pub mod federation_room_sync;
pub(crate) mod federation_transport;
mod github;
pub mod goal;
pub mod handoff;
pub mod inbox;
pub mod mcp;
pub mod mcp_hub;
pub mod memory_v2;
pub mod models;
pub mod modules;
#[cfg(not(feature = "bundled-adapters"))]
pub mod plugins;
mod process_logs;
pub mod queue;
pub mod relay;
pub mod room_policy;
pub mod rounds;
pub mod routes;
pub mod schedules;
pub mod state;
pub mod stdio_cmd;
pub mod web_ui;
pub mod webhook;
mod workspace_routing;
pub mod workspace_sync;
mod worktree_conflicts;
pub mod worktrees;
pub mod ws;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header::ACCEPT},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use flock_core::antigravity::{AntigravityHookRequest, AntigravityHookResponse};
use flock_core::{
    COMMAND_LOG_MAX_OUTPUT_BYTES, CommandLogEntry, DeliveryRecord, DeliveryStatus,
    DispatchPreference, HarnessKind, SessionStrategy, WsUiEvent, now_unix_ms, truncate_utf8_bytes,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};
use tokio::net::TcpListener;

pub use inbox::HubInbox;
pub use mcp_hub::McpHubRuntime;
pub use queue::spawn_queue_worker;
pub use state::{
    AdapterHandle, HarnessManager, HubState, LiveHarnessManager, RpcResult, WsAdapterBus,
    default_installer_registry, new_sessiongraph_engine, sessiongraph_source_for_harness,
};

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

async fn require_peer_or_admin_middleware(req: Request, next: Next) -> Response {
    match req.extensions().get::<auth::AuthRole>() {
        Some(auth::AuthRole::Admin | auth::AuthRole::Peer) => next.run(req).await,
        _ => (StatusCode::FORBIDDEN, "peer or admin privileges required").into_response(),
    }
}

/// Bridges store-backed pending deliveries into Antigravity's `Stop` lifecycle hook and
/// broadcasts peer status updates on adapter lifecycle endpoints without coupling core routing
/// to Antigravity protocol internals.
async fn antigravity_adapter_hook_bridge(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    if state.runtime_adapter(HarnessKind::Antigravity).is_none() {
        return next.run(req).await;
    }
    if method == Method::POST && path.ends_with("/register-env") {
        let resp = next.run(req).await;
        if resp.status().is_success() {
            state.broadcast_peer_update("antigravity").await;
        }
        return resp;
    }

    if method != Method::POST || !path.ends_with("/hook") {
        return next.run(req).await;
    }

    let (parts, body) = req.into_parts();
    let body_bytes = match to_bytes(body, 2 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return next.run(Request::from_parts(parts, Body::empty())).await,
    };

    let parsed_req = serde_json::from_slice::<AntigravityHookRequest>(&body_bytes).ok();
    let mut staged_deliveries: Vec<(DeliveryRecord, String)> = Vec::new();
    let mut staged_for_pre_invocation = false;

    if let Some(ref hook_req) = parsed_req {
        let event = if !hook_req.event.trim().is_empty() {
            hook_req.event.trim()
        } else {
            hook_req
                .payload
                .hook_event_name
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
        };
        let is_stop = matches!(event, "Stop" | "stop");
        let is_pre_invocation_first = matches!(event, "PreInvocation" | "pre_invocation")
            && hook_req.payload.invocation_num == Some(0);
        let continuation_active = hook_req.payload.continuation_active.unwrap_or(false);
        let conv_id = hook_req
            .payload
            .conversation_id
            .as_deref()
            .filter(|s| flock_core::antigravity::validate_session_id(s));

        if ((is_stop && !continuation_active) || is_pre_invocation_first)
            && matches!(state.store.is_paused(), Ok(false))
            && let Some(conv_id) = conv_id
            // Staging while a waiter is listening could reset its deliveries to WaitingIdle
            // and cause duplicate delivery.
            && !state.antigravity_adapter().inbox().has_waiter(conv_id).await
            && state.antigravity_adapter().inbox().pending_count(conv_id).await == 0
            && let Ok(pending) = state.store.list_pending_deliveries()
        {
            let mut staged_msgs = Vec::new();
            for d in pending {
                let Some(peer) = state
                    .store
                    .get_peer(&d.target_peer)
                    .ok()
                    .flatten()
                    .filter(|p| {
                        p.harness_kind == HarnessKind::Antigravity
                            && p.permissions.dispatch_preference != DispatchPreference::CliOnly
                    })
                else {
                    continue;
                };
                if state.store.request_is_stopped(&d.message_id).unwrap_or(false)
                    || state.store.is_room_paused(&d.room_id).unwrap_or(false)
                {
                    continue;
                }
                let matches_session = match d.target_session.as_deref() {
                    Some(sid) => sid == conv_id,
                    None => {
                        // On PreInvocation only drain deliveries explicitly pinned to
                        // this conversation so Auto deliveries are never hijacked.
                        !is_pre_invocation_first
                            && matches!(d.session_strategy, SessionStrategy::Auto)
                            && peer.permissions.allow_reuse_session
                    }
                };
                if !matches_session {
                    continue;
                }
                let Ok(Some(msg)) = state.store.get_message(&d.message_id) else {
                    continue;
                };
                let Ok(Some(channel_id)) = state.store.message_channel_id(&d.room_id, &msg.id) else {
                    continue;
                };
                // A hook is a claimant, just like a waiting room window. It
                // cannot steal a pending Pull or another session's receipt.
                let _guard = state.lock_delivery_updates();
                if d.wait_reason.as_deref() == Some(flock_store::LOCAL_PULL_PENDING)
                    || !crate::inbox::can_claim(&state, &channel_id, &d, Some(conv_id), &msg)
                    || state.hub_inbox.absorbs(&d, &msg, &channel_id, &state)
                    || !matches!(state.store.session_dispatch_active(&d.target_peer, conv_id), Ok(false))
                {
                    continue;
                }
                let reserved = DeliveryRecord {
                    status: DeliveryStatus::Dispatched,
                    target_session: Some(conv_id.to_string()),
                    attempts: d.attempts + 1,
                    debounce_until: None,
                    next_retry_at: None,
                    wait_reason: None,
                    ..d.clone()
                };
                if let Ok(Some(dispatched)) = state
                    .store
                    .update_delivery_if_current(&d, &reserved, true)
                {
                    state.broadcast_ui(WsUiEvent::DeliveryUpdated(dispatched.clone()));
                    staged_deliveries.push((dispatched, conv_id.to_string()));
                    staged_msgs.push(msg);
                    // A hook has a single transcript tail and return owner.
                    // Keep all other requests pending for their own turn.
                    break;
                }
            }
            if !staged_msgs.is_empty() {
                staged_for_pre_invocation = is_pre_invocation_first;
                state
                    .antigravity_adapter()
                    .inbox()
                    .push_messages(conv_id, staged_msgs)
                    .await;
            }
        }
    }

    let rebuilt = Request::from_parts(parts, Body::from(body_bytes));
    let resp = next.run(rebuilt).await;

    if let Some(ref hook_req) = parsed_req {
        let event = if !hook_req.event.trim().is_empty() {
            hook_req.event.trim()
        } else {
            hook_req
                .payload
                .hook_event_name
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
        };
        let is_stop = matches!(event, "Stop" | "stop");
        let continuation_active = hook_req.payload.continuation_active.unwrap_or(false);
        let conv_id = hook_req
            .payload
            .conversation_id
            .as_deref()
            .filter(|s| flock_core::antigravity::validate_session_id(s))
            .map(str::to_string);
        if is_stop
            && !continuation_active
            && staged_deliveries.is_empty()
            && resp.status().is_success()
        {
            state.schedule_background_index_with_delay(std::time::Duration::from_secs(5));
            if let Some(cid) = conv_id {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    goal::on_session_turn_completed(st, "antigravity", &cid, None, "").await;
                });
            }
        }
    }

    if staged_deliveries.is_empty() {
        if resp.status().is_success() {
            state.broadcast_peer_update("antigravity").await;
        }
        return resp;
    }

    let (resp_parts, resp_body) = resp.into_parts();
    let resp_bytes = to_bytes(resp_body, 2 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let parsed_hook_resp = serde_json::from_slice::<AntigravityHookResponse>(&resp_bytes).ok();
    let accepted = resp_parts.status.is_success()
        && parsed_hook_resp.as_ref().is_some_and(|r| {
            if staged_for_pre_invocation {
                r.inject_steps
                    .as_ref()
                    .is_some_and(|steps| !steps.is_empty())
            } else {
                r.decision.as_deref() == Some("continue")
            }
        });

    if accepted {
        let now = now_unix_ms();
        for (d, conv_id) in &staged_deliveries {
            let received = DeliveryRecord {
                status: DeliveryStatus::Delivered,
                target_session: Some(conv_id.clone()),
                wait_reason: None,
                last_error: None,
                delivered_at: Some(now),
                ..d.clone()
            };
            if let Ok(Some(updated)) = state.store.update_delivery_if_current(d, &received, false) {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                crate::queue::notify_origin_delivery_status(&state, &updated);
            }
        }
    } else {
        if let Some(ref hook_req) = parsed_req {
            let event = if !hook_req.event.trim().is_empty() {
                hook_req.event.trim()
            } else {
                hook_req
                    .payload
                    .hook_event_name
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
            };
            let is_stop = matches!(event, "Stop" | "stop");
            let continuation_active = hook_req.payload.continuation_active.unwrap_or(false);
            if is_stop && !continuation_active {
                state.schedule_background_index_with_delay(std::time::Duration::from_secs(5));
            }
        }
        let rejected_reason = if staged_for_pre_invocation {
            "app_hook_rejected: PreInvocation hook did not inject queued message"
        } else {
            "app_hook_rejected: Stop hook did not continue turn"
        };
        for (d, conv_id) in &staged_deliveries {
            state.antigravity_adapter().inbox()
                .remove_messages_by_id(Some(conv_id), std::slice::from_ref(&d.message_id)).await;
            let unknown = !resp_parts.status.is_success() || parsed_hook_resp.is_none();
            let rejected = DeliveryRecord {
                status: if unknown {
                    DeliveryStatus::Dispatched
                } else if state.store.request_is_stopped(&d.message_id).unwrap_or(true) {
                    DeliveryStatus::Cancelled
                } else {
                    DeliveryStatus::WaitingIdle
                },
                wait_reason: Some(if unknown {
                    flock_store::DISPATCH_RESULT_UNKNOWN
                } else {
                    rejected_reason
                }.into()),
                ..d.clone()
            };
            if let Ok(Some(updated)) = state.store.update_delivery_if_current(d, &rejected, false) {
                state.broadcast_ui(WsUiEvent::DeliveryUpdated(updated.clone()));
                crate::queue::notify_origin_delivery_status(&state, &updated);
            }
        }
    }

    state.broadcast_peer_update("antigravity").await;
    Response::from_parts(resp_parts, Body::from(resp_bytes))
}

pub fn build_router(state: Arc<HubState>) -> Router {
    let mcp_service = mcp::build_mcp_service(Arc::clone(&state));
    let mcp_router = Router::new()
        .route_service("/mcp", mcp_service)
        .layer(middleware::from_fn(normalize_mcp_accept_header));

    #[cfg(feature = "bundled-adapters")]
    use flock_adapter_antigravity::routes::router as ag_router;
    #[cfg(not(feature = "bundled-adapters"))]
    use crate::plugins::antigravity::router as ag_router;
    let antigravity_router = ag_router(state.antigravity_adapter()).layer(
            middleware::from_fn_with_state(Arc::clone(&state), antigravity_adapter_hook_bridge),
        );

    let cors = auth::build_cors_layer();

    let peer_router = Router::new()
        .route(
            "/api/v1/rooms/{id}/summary",
            put(routes::put_room_summary).delete(routes::clear_room_summary),
        )
        .route("/api/v1/schedules", get(schedules::list_schedules))
        .route("/api/v1/schedules/{id}", get(schedules::get_schedule))
        .route(
            "/api/v1/schedules/{id}/runs",
            get(schedules::list_schedule_runs),
        )
        .route("/api/v1/worktrees", post(worktrees::create_worktree_route))
        .route(
            "/api/v1/worktrees/{id}/merge",
            post(worktrees::merge_worktree_route),
        )
        .route(
            "/api/v1/worktrees/{id}",
            axum::routing::delete(worktrees::delete_worktree_route),
        )
        .route("/api/v1/worktrees/gc", post(worktrees::gc_worktrees_route))
        .route(
            "/api/v1/worktrees/conflicts",
            post(worktree_conflicts::route).layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .route_layer(middleware::from_fn(require_peer_or_admin_middleware))
        .with_state(Arc::clone(&state));

    let admin_router = Router::new()
        .merge(github::router(&state))
        .route("/api/v1/schedules", post(schedules::create_schedule))
        .route(
            "/api/v1/schedules/{id}",
            patch(schedules::update_schedule).delete(schedules::delete_schedule),
        )
        .route(
            "/api/v1/schedules/{id}/run",
            post(schedules::run_schedule_now),
        )
        .route(
            "/api/v1/peers/{id}",
            put(routes::upsert_peer).delete(routes::delete_peer),
        )
        .route(
            "/api/v1/rooms/{id}",
            patch(routes::update_room).delete(routes::delete_room),
        )
        .route(
            "/api/v1/rooms/{id}/human-message/preview",
            post(routes::preview_human_channel_message),
        )
        .route(
            "/api/v1/rooms/{id}/human-message",
            post(routes::post_human_channel_message),
        )
        .route(
            "/api/v1/rooms/{id}/ai-handoff",
            get(routes::get_room_ai_handoff).put(routes::put_room_ai_handoff),
        )
        .route(
            "/api/v1/rooms/{id}/pause",
            post(routes::pause_room),
        )
        .route(
            "/api/v1/rooms/{id}/resume",
            post(routes::resume_room),
        )
        .route("/api/v1/rooms/{id}/goals", post(routes::create_room_goal))
        .route(
            "/api/v1/approvals/{id}/resolve",
            post(routes::resolve_approval),
        )
        .route(
            "/api/v1/deliveries/{id}/cancel",
            post(routes::cancel_delivery),
        )
        .route(
            "/api/v1/requests/{request_id}/stop",
            post(routes::stop_request),
        )
        .route(
            "/api/v1/deliveries/{id}/retry",
            post(routes::retry_delivery),
        )
        .route("/api/v1/control/pause", post(routes::control_pause))
        .route("/api/v1/control/resume", post(routes::control_resume))
        .route(
            "/api/v1/control/sleep",
            get(routes::get_sleep_status).post(routes::control_sleep),
        )
        .route("/api/v1/control/wake", post(routes::control_wake))
        .route(
            "/api/v1/control/sleep-config",
            put(routes::set_sleep_config),
        )
        .route("/api/v1/harnesses/apply", post(routes::harnesses_apply))
        .route(
            "/api/v1/harnesses/rollback",
            post(routes::harnesses_rollback),
        )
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
        .route("/api/v1/skills", post(routes::skill_upsert))
        .route("/api/v1/skills/import", post(routes::skill_import))
        .route(
            "/api/v1/skills/{id}",
            axum::routing::delete(routes::skill_delete),
        )
        .route("/api/v1/skills/{id}/peers", put(routes::skill_set_peers))
        .route("/api/v1/skills/adopt", post(routes::skill_adopt))
        .route("/api/v1/skills/rollback", post(routes::skill_rollback))
        .route("/api/v1/assets/sources", post(routes::assets_add_source))
        .route(
            "/api/v1/assets/sources/{kind}/{id}",
            axum::routing::delete(routes::assets_remove_source),
        )
        .route(
            "/api/v1/goals/{id}",
            axum::routing::delete(routes::delete_goal),
        )
        .route(
            "/api/v1/logs/commands",
            get(routes::list_command_logs).delete(routes::clear_command_logs),
        )
        .route("/api/v1/logs/daemon", get(routes::get_daemon_logs))
        .route(
            "/api/v1/logs/timeline",
            get(routes::list_timeline).delete(routes::clear_diagnostics),
        )
        .route(
            "/api/v1/logs/frontend",
            post(routes::report_frontend).layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/v1/federation/status",
            get(federation::get_federation_status),
        )
        .route(
            "/api/v1/federation/config",
            put(federation::update_federation_config_route),
        )
        .route(
            "/api/v1/federation/iroh/install",
            post(federation::install_iroh_module_route)
                .delete(federation::uninstall_iroh_module_route),
        )
        .route(
            "/api/v1/federation/iroh/update",
            post(federation::update_iroh_module_route),
        )
        .route(
            "/api/v1/modules/{id}/install",
            post(routes::install_module_route),
        )
        .route(
            "/api/v1/modules/{id}/uninstall",
            post(routes::uninstall_module_route),
        )
        .route(
            "/api/v1/modules/{id}/update",
            post(routes::update_module_route),
        )
        .route(
            "/api/v1/modules/{id}/enable",
            post(routes::enable_module_route),
        )
        .route(
            "/api/v1/modules/{id}/disable",
            post(routes::disable_module_route),
        )
        .route(
            "/api/v1/federation/tokens",
            post(federation::create_federation_token_route),
        )
        .route(
            "/api/v1/federation/tokens/{id}",
            axum::routing::delete(federation::delete_federation_token_route),
        )
        .route(
            "/api/v1/federation/hubs",
            get(federation::list_remote_hubs_route).post(federation::create_remote_hub_route),
        )
        .route(
            "/api/v1/federation/hubs/{id}",
            put(federation::update_remote_hub_route).delete(federation::delete_remote_hub_route),
        )
        .route(
            "/api/v1/federation/hubs/{id}/test",
            post(federation::test_remote_hub_route),
        )
        .route(
            "/api/v1/federation/hubs/{id}/sync",
            post(federation::sync_remote_hub_route),
        )
        .route(
            "/api/v1/federation/lan-nodes",
            get(federation::list_lan_nodes_route),
        )
        .route(
            "/api/v1/federation/invites",
            get(federation::list_federation_invites_route)
                .post(federation::create_federation_invite_route),
        )
        .route(
            "/api/v1/federation/invites/{id}",
            axum::routing::delete(federation::revoke_federation_invite_route),
        )
        .route(
            "/api/v1/federation/invites/connect",
            post(federation::redeem_federation_invite_client_route),
        )
        .route("/api/v1/ui/session", post(web_ui::create_ui_session_route))
        .route(
            "/api/v1/federation/pair/initiate",
            post(federation::initiate_pairing_route),
        )
        .route(
            "/api/v1/federation/pair/requests",
            get(federation::list_pair_requests_route),
        )
        .route(
            "/api/v1/federation/pair/requests/{id}/approve",
            post(federation::approve_pair_request_route),
        )
        .route(
            "/api/v1/federation/pair/requests/{id}/reject",
            post(federation::reject_pair_request_route),
        )
        .route(
            "/api/v1/workspaces/projections/{id}/apply",
            post(workspace_sync::admin_apply_route),
        )
        .route(
            "/api/v1/workspaces/projections/{id}/rollback",
            post(workspace_sync::admin_rollback_route),
        )
        .route(
            "/api/v1/workspaces/projections/{id}",
            axum::routing::delete(workspace_sync::admin_delete_projection_route),
        )
        .route(
            "/api/v1/workspaces/storage/gc",
            post(workspace_sync::admin_gc_route),
        )
        .route("/ws/ui", get(ws::ws_ui_handler))
        .route(
            "/api/webhooks/outbound",
            get(webhook::list_outbound_webhooks).post(webhook::create_outbound_webhook),
        )
        .route(
            "/api/webhooks/outbound/{id}",
            get(webhook::get_outbound_webhook)
                .put(webhook::update_outbound_webhook)
                .patch(webhook::update_outbound_webhook)
                .delete(webhook::delete_outbound_webhook),
        )
        .route(
            "/api/webhooks/outbound/{id}/test",
            post(webhook::test_outbound_webhook),
        )
        .route(
            "/api/webhooks/outbound/{id}/deliveries",
            get(webhook::list_outbound_deliveries),
        )
        .route(
            "/api/webhooks/deliveries",
            get(webhook::list_all_deliveries),
        )
        .route(
            "/api/webhooks/inbound",
            get(webhook::list_inbound_webhooks).post(webhook::create_inbound_webhook),
        )
        .route(
            "/api/webhooks/inbound/{id}",
            get(webhook::get_inbound_webhook)
                .put(webhook::update_inbound_webhook)
                .patch(webhook::update_inbound_webhook)
                .delete(webhook::delete_inbound_webhook),
        )
        .route(
            "/api/webhooks/inbound/{id}/rotate-token",
            post(webhook::rotate_inbound_webhook_token),
        )
        .merge(memory_v2::memory_v2_write_router())
        .route_layer(middleware::from_fn(auth::require_admin_middleware))
        .with_state(Arc::clone(&state));

    Router::new()
        .route("/", get(web_ui::serve_index_route))
        .route("/index.html", get(web_ui::serve_index_route))
        .route("/favicon.png", get(web_ui::serve_favicon_route))
        .route("/assets/{*path}", get(web_ui::serve_asset_route))
        .route(
            "/api/v1/ui/exchange",
            post(web_ui::exchange_ui_session_route),
        )
        .route("/webhooks/in/{id}", post(webhook::trigger_inbound_webhook))
        .route("/healthz", get(routes::healthz))
        .route("/api/v1/status", get(routes::status))
        .route("/api/v1/modules", get(routes::list_modules_route))
        .route("/api/v1/modules/{id}", get(routes::get_module_route))
        .route("/api/v1/peers", get(routes::list_peers))
        .route(
            "/api/v1/peers/{id}/sessions",
            get(routes::list_peer_sessions),
        )
        .route(
            "/api/v1/peers/{id}/models",
            get(routes::list_peer_models),
        )
        .route(
            "/api/v1/peers/{id}/workspaces",
            get(routes::list_peer_workspaces),
        )
        .route(
            "/api/v1/rooms",
            get(routes::list_rooms).post(routes::create_room),
        )
        .route("/api/v1/rooms/{id}", get(routes::get_room))
        .route("/api/v1/worktrees", get(worktrees::list_worktrees_route))
        .route("/api/v1/worktrees/{id}", get(worktrees::get_worktree_route))
        .route(
            "/api/v1/rooms/{id}/messages",
            get(routes::get_room_messages).post(routes::post_room_channel_message),
        )
        .route("/api/v1/rooms/{id}/channels", get(routes::get_room_channels))
        .merge(rounds::router())
        .route("/api/v1/rooms/{id}/usage", get(routes::get_room_usage))
        .route("/api/v1/rooms/{id}/wait", get(routes::wait_channel_messages))
        .route(
            "/api/v1/rooms/{id}/messages/{message_id}",
            get(routes::get_room_message),
        )
        .route(
            "/api/v1/rooms/{id}/messages/{message_id}/work-record",
            get(routes::get_message_work_record),
        )
        .route("/api/v1/messages", post(routes::post_channel_message))
        .route("/api/v1/messages/search", get(routes::search_messages))
        .route("/api/v1/approvals", get(routes::list_approvals))
        .route(
            "/api/v1/rooms/{id}/approvals",
            get(routes::list_room_approvals),
        )
        .route(
            "/api/v1/rooms/{id}/attachments",
            post(routes::upload_room_attachment),
        )
        .route(
            "/api/v1/attachments/{room_id}/{filename}",
            get(routes::get_room_attachment),
        )
        .route("/api/v1/deliveries", get(routes::list_deliveries))
        .route(
            "/api/v1/sessiongraph/query",
            post(routes::sessiongraph_query),
        )
        .route(
            "/api/v1/sessiongraph/status",
            get(routes::sessiongraph_status),
        )
        .route(
            "/api/v1/sessiongraph/setup",
            get(routes::sessiongraph_setup),
        )
        .route(
            "/api/v1/sessiongraph/discover",
            get(routes::sessiongraph_discover),
        )
        .route("/api/v1/sessiongraph/sync", post(routes::sessiongraph_sync))
        .route(
            "/api/v1/sessiongraph/sync/cancel",
            post(routes::sessiongraph_cancel),
        )
        .route(
            "/api/v1/sessiongraph/sync-status",
            get(routes::sessiongraph_sync_status),
        )
        .route("/api/v1/harnesses", get(routes::harnesses_detect))
        .route("/api/v1/harnesses/doctor", get(routes::harnesses_doctor))
        .route("/api/v1/mcp/overview", get(routes::mcp_overview))
        .route("/api/v1/mcp/tools/list", post(routes::mcp_tools_list))
        .route("/api/v1/mcp/tools/schema", post(routes::mcp_tools_schema))
        .route("/api/v1/mcp/tools/call", post(routes::mcp_tools_call))
        .route("/api/v1/skills/overview", get(routes::skills_overview))
        .route(
            "/api/v1/skills/{id}/content",
            get(routes::skill_read_content),
        )
        .route("/api/v1/assets/sources", get(routes::assets_list_sources))
        .route(
            "/api/v1/goals",
            get(routes::list_goals).post(routes::create_goal),
        )
        .route("/api/v1/goals/{id}", get(routes::get_goal))
        .route("/api/v1/goals/{id}/wait", get(routes::wait_goal_events))
        .route("/api/v1/goals/{id}/events", get(routes::list_goal_events))
        .route("/api/v1/goals/{id}/control", post(routes::control_goal))
        .route(
            "/api/v1/goals/{id}/tasks/{task_id}/report",
            post(routes::report_goal_task_with_goal),
        )
        .route(
            "/api/v1/goals/tasks/{task_id}/report",
            post(routes::report_goal_task),
        )
        .route(
            "/api/v1/workspaces/projections",
            get(workspace_sync::admin_list_projections_route),
        )
        .route(
            "/api/v1/workspaces/storage",
            get(workspace_sync::admin_storage_summary_route),
        )
        .route(
            "/api/v1/workspaces/projections/preview",
            post(workspace_sync::admin_preview_route),
        )
        .route(
            "/api/v1/workspaces/projections/seed",
            post(workspace_sync::admin_seed_route),
        )
        .route(
            "/api/v1/workspaces/projections/{id}/diff",
            get(workspace_sync::admin_diff_route),
        )
        .route("/ws/adapter/{peer_id}", get(ws::ws_adapter_handler))
        .route("/ws/federation", get(federation::ws_federation_handler))
        .route(
            "/api/v1/federation/info",
            get(federation::federation_info_route),
        )
        .route(
            "/api/v1/federation/skill",
            get(federation::federation_skill_route),
        )
        .route(
            "/api/v1/federation/peers",
            get(federation::federation_peers_route),
        )
        .route(
            "/api/v1/federation/sessions",
            post(federation::federation_sessions_route),
        )
        .route(
            "/api/v1/federation/sessiongraph/query",
            post(federation::federation_sessiongraph_route),
        )
        .route(
            "/api/v1/federation/rooms/{room_id}/messages",
            get(federation::federation_room_messages_route),
        )
        .route(
            "/api/v1/federation/work-record",
            get(federation::federation_work_record_route),
        )
        .route(
            "/api/v1/federation/dispatch",
            post(federation::federation_dispatch_route),
        )
        .route(
            "/api/v1/federation/attachment",
            post(federation::federation_attachment_route),
        )
        .route(
            "/api/v1/federation/push",
            post(federation::federation_push_route),
        )
        .route(
            "/api/v1/federation/reply",
            post(federation::federation_cloud_reply_route),
        )
        .route(
            "/api/v1/federation/goals/dispatch",
            post(federation::federation_goal_dispatch_route),
        )
        .route(
            "/api/v1/federation/goals/answer",
            post(federation::federation_goal_answer_route),
        )
        .route(
            "/api/v1/federation/goals/cancel",
            post(federation::federation_goal_cancel_route),
        )
        .route(
            "/api/v1/federation/inbox",
            get(federation::federation_cloud_inbox_route),
        )
        .route(
            "/api/v1/federation/inbox/ack",
            post(federation::federation_cloud_inbox_ack_route),
        )
        .route(
            "/api/v1/federation/invites/redeem",
            post(federation::incoming_invite_redeem_route),
        )
        .route(
            "/api/v1/federation/pair/request",
            post(federation::incoming_pair_request_route),
        )
        .route(
            "/api/v1/federation/pair/status/{id}",
            get(federation::poll_pair_status_route),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/seed/manifest",
            post(workspace_sync::fed_seed_manifest_route).layer(
                axum::extract::DefaultBodyLimit::max(
                    workspace_sync::MAX_WORKSPACE_MANIFEST_HTTP_BYTES,
                ),
            ),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/seed/blobs/{hash}",
            post(workspace_sync::fed_seed_blob_route).layer(axum::extract::DefaultBodyLimit::max(
                workspace_sync::MAX_WORKSPACE_ARCHIVE_HTTP_BYTES,
            )),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/seed/archive",
            post(workspace_sync::fed_seed_archive_route).layer(
                axum::extract::DefaultBodyLimit::max(
                    workspace_sync::MAX_WORKSPACE_ARCHIVE_HTTP_BYTES,
                ),
            ),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/seed/commit",
            post(workspace_sync::fed_seed_commit_route).layer(
                axum::extract::DefaultBodyLimit::max(
                    workspace_sync::MAX_WORKSPACE_MANIFEST_HTTP_BYTES,
                ),
            ),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/candidate/manifest",
            get(workspace_sync::fed_candidate_manifest_route),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/candidate/blobs/{hash}",
            get(workspace_sync::fed_candidate_blob_route),
        )
        .route(
            "/api/v1/federation/workspaces/{id}/ack",
            post(workspace_sync::fed_ack_route),
        )
        .merge(memory_v2::memory_v2_read_router())
        .with_state(Arc::clone(&state))
        .merge(peer_router)
        .merge(admin_router)
        .nest("/api/v1/adapters/antigravity", antigravity_router)
        .merge(mcp_router)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            log_tagged_tool_requests,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            activity_and_wake_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            auth::bearer_auth_middleware,
        ))
        .layer(cors)
        .layer(middleware::from_fn_with_state(
            state,
            auth::host_origin_middleware,
        ))
}

fn is_passive_request(req: &Request) -> bool {
    let method = req.method();
    if method == axum::http::Method::OPTIONS {
        return true;
    }
    let path = req.uri().path();
    if path == "/healthz" {
        return true;
    }
    if method == axum::http::Method::POST && path == "/api/v1/control/sleep" {
        return true;
    }
    if method == axum::http::Method::GET
        && (path == "/api/v1/control/sleep"
            || path == "/ws/ui"
            || path == "/"
            || path == "/index.html"
            || path == "/favicon.png"
            || path.starts_with("/assets/")
            || path.ends_with("/sidecar/next-command"))
    {
        return true;
    }
    if method == axum::http::Method::GET {
        let hdr_passive = req
            .headers()
            .get("x-flock-passive")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
        let query_passive = req.uri().query().is_some_and(|q| {
            q.split('&')
                .any(|kv| kv == "passive=1" || kv == "passive=true")
        });
        if hdr_passive || query_passive {
            return true;
        }
    }
    false
}

/// Automatically wakes a deeply sleeping daemon on any active business/MCP/CLI/WS-adapter
/// request while letting passive health/status probes observe state without waking.
async fn activity_and_wake_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    if !is_passive_request(&req) {
        state.touch_activity().await;
    }
    next.run(req).await
}

/// Logs native harness tool calls (e.g. from `dsh-plugin-flock`) that tag requests with
/// `x-flock-tool: <tool_name>` and `x-flock-peer: <peer_id>`. Untagged HTTP traffic (UI polling,
/// health checks, etc.) incurs a single header lookup with zero body buffering.
async fn log_tagged_tool_requests(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(tool_name) = req
        .headers()
        .get("x-flock-tool")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return next.run(req).await;
    };

    let started = Instant::now();
    let timestamp_ms = now_unix_ms();
    // A malformed caller must not be attributed to the default peer or trigger a
    // command-log write and broadcast, even when the downstream route rejects it.
    let peer_raw = match routes::peer_from_headers(req.headers()) {
        Ok(peer) => peer.unwrap_or("dsh").to_owned(),
        Err(err) => return error::HubHttpError(err).into_response(),
    };

    const MAX_LOG_REQ_BYTES: usize = 8 * 1024 * 1024;
    const MAX_LOG_RESP_BYTES: usize = 16 * 1024 * 1024;

    // Match the MCP Memory policy: keep the audit event, but never persist
    // credentials, note text, search queries or generated previews in logs.
    let path = req.uri().path();
    let private = tool_name == "flock_memory"
        || path.starts_with("/api/v1/memory/")
        || path.starts_with("/api/v1/sessiongraph/vault")
        || matches!(
            path,
            "/api/v1/sessiongraph/context"
                | "/api/v1/sessiongraph/conflicts"
                | "/api/v1/sessiongraph/learning"
        );
    let (args_summary, rebuilt) = if private {
        (String::new(), req)
    } else {
        let (parts, body) = req.into_parts();
        let query_str = parts.uri.query().unwrap_or("").to_string();
        let req_bytes = to_bytes(body, MAX_LOG_REQ_BYTES).await.unwrap_or_default();
        let args_summary = if !req_bytes.is_empty() {
            String::from_utf8_lossy(&req_bytes).to_string()
        } else if !query_str.is_empty() {
            format!("?{query_str}")
        } else {
            String::new()
        };
        (
            args_summary,
            Request::from_parts(parts, Body::from(req_bytes)),
        )
    };
    let resp = next.run(rebuilt).await;
    let status = resp.status();
    let ok = status.is_success();

    let content_len = resp
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());

    let (resp_out, resp_rebuilt) = if private {
        (String::new(), resp)
    } else if content_len.is_some_and(|n| n > MAX_LOG_RESP_BYTES) {
        ("[response > 16 MiB omitted]".to_string(), resp)
    } else {
        let (resp_parts, resp_body) = resp.into_parts();
        match to_bytes(resp_body, MAX_LOG_RESP_BYTES).await {
            Ok(resp_bytes) => {
                let text = String::from_utf8_lossy(&resp_bytes).to_string();
                (
                    text,
                    Response::from_parts(resp_parts, Body::from(resp_bytes)),
                )
            }
            Err(_) => (
                "[response > 16 MiB omitted]".to_string(),
                Response::from_parts(resp_parts, Body::empty()),
            ),
        }
    };

    let command_line = if args_summary.is_empty() {
        format!("mcp {tool_name}")
    } else {
        format!("mcp {tool_name} {args_summary}")
    };
    let mut argv = vec!["mcp".to_string(), tool_name.clone()];
    if !args_summary.is_empty() {
        argv.push(args_summary);
    }

    state.record_command_log(CommandLogEntry {
        seq: 0,
        id: format!("tool-{}", uuid::Uuid::new_v4()),
        timestamp_ms,
        command: tool_name,
        argv,
        command_line,
        cwd: None,
        source: format!("mcp:{peer_raw}"),
        pid: std::process::id(),
        exit_code: if ok { 0 } else { status.as_u16() as i32 },
        ok,
        duration_ms: started.elapsed().as_millis() as u64,
        output: if ok {
            truncate_utf8_bytes(&resp_out, COMMAND_LOG_MAX_OUTPUT_BYTES)
        } else {
            String::new()
        },
        error: if ok {
            None
        } else {
            Some(truncate_utf8_bytes(&resp_out, COMMAND_LOG_MAX_OUTPUT_BYTES))
        },
    });

    resp_rebuilt
}

async fn init_and_spawn_workers(state: &Arc<HubState>) {
    if let Ok(reconciled) = state.store.reconcile_running_tasks_on_boot(now_unix_ms()) {
        for (detail, task) in reconciled {
            goal::emit_goal_attention(
                state,
                &detail,
                Some(&task),
                "needs_review",
                &format!(
                    "Task [{}] \"{}\" was interrupted by daemon restart; review and approve or retry.",
                    task.key, task.title
                ),
            )
            .await;
        }
    }
    spawn_queue_worker(Arc::clone(state));
    schedules::spawn_scheduler(Arc::clone(state));
    workspace_sync::spawn_projection_ttl_sweeper(Arc::clone(state));
    state.spawn_antigravity_reply_worker();
    goal::spawn_goal_worker(Arc::clone(state));
    spawn_command_log_watcher(Arc::clone(state));
    state.mcp_hub.spawn_idle_reaper_with_sleep(
        Arc::clone(&state.sleeping),
        Arc::clone(&state.sleep_wake_notify),
    );
    federation::spawn_federation_workers(Arc::clone(state));
    {
        let st = Arc::clone(state);
        tokio::spawn(async move {
            st.modules.reconcile_enabled(&st).await;
            // Recovery needs the worktree endpoint created by module startup.
            github::start(st).await;
        });
    }
    // The CLI can already have queued the initial scan. Both paths debounce
    // through the same five-second timer, including embedded Hub servers.
    if state.sessiongraph_snapshot().run_seq == 0 {
        state.spawn_background_index();
    }
    state.spawn_sessiongraph_freshness_loop();
    spawn_idle_sleep_monitor(Arc::clone(state));
}

pub fn spawn_idle_sleep_monitor(state: Arc<HubState>) {
    tokio::spawn(async move {
        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            let override_dur = state.idle_sleep_test_override.lock().ok().and_then(|g| *g);
            let timeout_dur = match override_dur {
                Some(d) => d,
                None => {
                    let mins = state.idle_sleep_minutes();
                    if mins == 0 {
                        state.sleep_wake_notify.notified().await;
                        continue;
                    }
                    std::time::Duration::from_secs(u64::from(mins).saturating_mul(60))
                }
            };
            if timeout_dur.is_zero() {
                state.sleep_wake_notify.notified().await;
                continue;
            }

            let last_ms = state.last_activity_ms.load(Ordering::Acquire);
            let elapsed_ms = now_unix_ms().saturating_sub(last_ms).max(0) as u64;
            let timeout_ms = timeout_dur.as_millis() as u64;
            if elapsed_ms < timeout_ms {
                let remaining = std::time::Duration::from_millis(timeout_ms - elapsed_ms);
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => {}
                    _ = state.sleep_wake_notify.notified() => {}
                }
                continue;
            }

            let blockers = state.collect_sleep_blockers();
            if blockers.is_empty() {
                let _ = state.enter_sleep(false).await;
            } else {
                tracing::debug!(?blockers, "idle sleep deferred due to active blockers");
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                    _ = state.sleep_wake_notify.notified() => {}
                }
            }
        }
    });
}

pub async fn serve(listener: TcpListener, state: Arc<HubState>) -> std::io::Result<()> {
    if let Ok(local_addr) = listener.local_addr() {
        state.federation.set_live_bind_addr(local_addr).await;
    }
    init_and_spawn_workers(&state).await;
    let router = build_router(state);
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
}

struct RebindChannelGuard {
    state: Arc<HubState>,
}

impl Drop for RebindChannelGuard {
    fn drop(&mut self) {
        self.state.federation.clear_rebind_channel();
    }
}

async fn bind_with_short_retry(addr: &str) -> std::io::Result<TcpListener> {
    let mut last_err = None;
    for attempt in 0..6 {
        match TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse && attempt < 5 => {
                last_err = Some(err);
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("failed to bind {addr}"),
        )
    }))
}

pub async fn serve_with_rebind(
    mut listener: TcpListener,
    state: Arc<HubState>,
    fixed_bind_addr: bool,
) -> std::io::Result<()> {
    let local_addr = listener.local_addr()?;
    let base_port = local_addr.port();
    state.federation.set_live_bind_addr(local_addr).await;
    init_and_spawn_workers(&state).await;
    let router = build_router(Arc::clone(&state));

    let (rebind_tx, mut rebind_rx) =
        tokio::sync::mpsc::unbounded_channel::<tokio::sync::oneshot::Sender<()>>();
    state.federation.register_rebind_channel(rebind_tx);
    let _guard = RebindChannelGuard {
        state: Arc::clone(&state),
    };

    if fixed_bind_addr {
        let initial_desired = state.federation.desired_listen_addr(base_port).await;
        let initial_current = state.federation.live_bind_addr().await;
        if initial_desired != initial_current {
            state
                .federation
                .set_bind_error(Some(format!(
                    "Bind address is pinned to {initial_current} (FLOCK_ADDR or --addr); restart without override to listen on {initial_desired}"
                )))
                .await;
        }
        let state_bg = Arc::clone(&state);
        tokio::spawn(async move {
            while let Some(done_tx) = rebind_rx.recv().await {
                let desired = state_bg.federation.desired_listen_addr(base_port).await;
                let current = state_bg.federation.live_bind_addr().await;
                if desired != current {
                    state_bg
                        .federation
                        .set_bind_error(Some(format!(
                            "Bind address is pinned to {current} (FLOCK_ADDR or --addr); restart without override to listen on {desired}"
                        )))
                        .await;
                } else {
                    state_bg.federation.set_bind_error(None).await;
                }
                state_bg.broadcast_ui(WsUiEvent::FederationUpdated);
                let _ = done_tx.send(());
            }
        });
        return axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    }

    loop {
        let make_svc = router
            .clone()
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server_fut = axum::serve(listener, make_svc);
        let ack_tx = tokio::select! {
            res = server_fut => return res,
            req = rebind_rx.recv() => match req {
                Some(tx) => tx,
                None => return Ok(()),
            }
        };

        let mut acks = vec![ack_tx];
        while let Ok(tx) = rebind_rx.try_recv() {
            acks.push(tx);
        }

        let desired = state.federation.desired_listen_addr(base_port).await;
        match bind_with_short_retry(&desired).await {
            Ok(new_listener) => {
                if let Ok(addr) = new_listener.local_addr() {
                    state.federation.set_live_bind_addr(addr).await;
                    tracing::info!(addr = %addr, "flockd listener rebound");
                }
                state.federation.set_bind_error(None).await;
                listener = new_listener;
            }
            Err(err) if desired.starts_with("0.0.0.0:") => {
                let fallback = format!("127.0.0.1:{base_port}");
                tracing::warn!(desired = %desired, fallback = %fallback, error = %err, "failed to rebind on all interfaces; falling back to loopback");
                match bind_with_short_retry(&fallback).await {
                    Ok(fb_listener) => {
                        if let Ok(addr) = fb_listener.local_addr() {
                            state.federation.set_live_bind_addr(addr).await;
                        }
                        state
                            .federation
                            .set_bind_error(Some(format!(
                                "Failed to bind {desired} ({err}); fell back to {fallback}"
                            )))
                            .await;
                        listener = fb_listener;
                    }
                    Err(fb_err) => {
                        for tx in acks {
                            let _ = tx.send(());
                        }
                        return Err(fb_err);
                    }
                }
            }
            Err(err) => {
                for tx in acks {
                    let _ = tx.send(());
                }
                return Err(err);
            }
        }

        for tx in acks {
            let _ = tx.send(());
        }
        state.broadcast_ui(WsUiEvent::FederationUpdated);
    }
}

type LogFileStamp = (Option<(SystemTime, u64)>, Option<(SystemTime, u64)>);

fn read_log_file_stamp(db_path: &Path) -> LogFileStamp {
    let meta = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
    };
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    (meta(db_path), meta(&wal_path))
}

pub fn spawn_command_log_watcher(state: Arc<HubState>) {
    tokio::spawn(async move {
        let store = state.command_log_store.clone();
        let db_path = store.path().to_path_buf();
        let conn_slot: Arc<Mutex<Option<flock_store::CommandLogWatcherConn>>> =
            Arc::new(Mutex::new(None));

        let init_seq = {
            let store = store.clone();
            let conn_slot = Arc::clone(&conn_slot);
            tokio::task::spawn_blocking(move || -> i64 {
                let Ok(conn) = store.open_watcher_conn(1000) else {
                    return 0;
                };
                let _ = conn.prune();
                let seq = conn.max_seq().unwrap_or(0);
                if let Ok(mut guard) = conn_slot.lock() {
                    *guard = Some(conn);
                }
                seq
            })
            .await
            .unwrap_or(0)
        };
        state
            .command_log_last_seq
            .fetch_max(init_seq, Ordering::SeqCst);

        let mut last_stamp: Option<LogFileStamp> = Some(read_log_file_stamp(&db_path));
        let mut last_prune = Instant::now();

        loop {
            if state.is_sleeping() {
                state.sleep_wake_notify.notified().await;
                continue;
            }
            if state.ui_tx.receiver_count() == 0 {
                tokio::select! {
                    _ = state.ui_sub_notify.notified() => {}
                    _ = state.sleep_wake_notify.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                }
            } else {
                tokio::select! {
                    _ = state.sleep_wake_notify.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_millis(1500)) => {}
                }
            }
            if state.is_sleeping() {
                continue;
            }
            let should_prune = last_prune.elapsed() >= std::time::Duration::from_secs(600);
            if should_prune {
                last_prune = Instant::now();
            }

            let stamp = read_log_file_stamp(&db_path);
            let stamp_changed = last_stamp.as_ref() != Some(&stamp);
            if !should_prune && !stamp_changed {
                continue;
            }
            last_stamp = Some(stamp);

            let has_subscribers = state.ui_tx.receiver_count() > 0;
            let cur_seq = state.command_log_last_seq.load(Ordering::SeqCst);
            let store = store.clone();
            let conn_slot = Arc::clone(&conn_slot);

            let res = tokio::task::spawn_blocking(
                move || -> Option<(i64, Vec<flock_core::CommandLogEntry>)> {
                    let mut guard = conn_slot.lock().ok()?;
                    if guard.is_none() {
                        *guard = store.open_watcher_conn(1000).ok();
                    }
                    let conn = guard.as_ref()?;
                    if should_prune {
                        let _ = conn.prune();
                    }
                    let max_seq = match conn.max_seq() {
                        Ok(s) => s,
                        Err(_) => {
                            // Drop cached connection on error so next tick reopens cleanly; never treat Err as 0.
                            *guard = None;
                            return None;
                        }
                    };
                    if max_seq < cur_seq {
                        if !has_subscribers {
                            return Some((max_seq, Vec::new()));
                        }
                        let entries = conn.list_after_seq(0, 100).unwrap_or_default();
                        let next_seq = entries.last().map(|e| e.seq).unwrap_or(max_seq);
                        return Some((next_seq, entries));
                    }
                    if max_seq > cur_seq {
                        if !has_subscribers {
                            // Always advance cursor when idle so reconnecting UIs avoid backlog replay storms.
                            return Some((max_seq, Vec::new()));
                        }
                        let entries = conn.list_after_seq(cur_seq, 100).unwrap_or_default();
                        let next_seq = entries.last().map(|e| e.seq).unwrap_or(cur_seq);
                        return Some((next_seq, entries));
                    }
                    Some((cur_seq, Vec::new()))
                },
            )
            .await;

            if let Ok(Some((next_seq, entries))) = res {
                // Use atomic update; handle clear resets when next_seq < cur_seq.
                if next_seq < cur_seq {
                    state.command_log_last_seq.store(next_seq, Ordering::SeqCst);
                } else {
                    state
                        .command_log_last_seq
                        .fetch_max(next_seq, Ordering::SeqCst);
                }
                for entry in entries {
                    state.broadcast_ui(WsUiEvent::CommandLogged(entry));
                }
            }
        }
    });
}
