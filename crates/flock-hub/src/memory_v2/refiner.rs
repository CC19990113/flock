//! Short-lived bridge for the managed Memory process. A peer review gets a
//! one-use operation, never an admin/worker credential or generic room access.
use crate::{HubState, auth::constant_time_eq, queue::validate_and_enqueue};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use flock_core::{
    HarnessKind, PeerEndpoint, PeerProfile, SendMessageRequest, SessionStrategy, TargetRoute,
};
use flock_sessiongraph::vault::{check_vault_path, scan_for_secrets};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

pub(super) struct Callback {
    pub header: HeaderValue,
    // Drop on proxy return/error/cancellation revokes all in-flight requests,
    // including previously accepted keep-alive connections.
    _lifetime: watch::Sender<()>,
}

struct Grant {
    hub: Arc<HubState>,
    feature: Option<&'static str>,
    used: AtomicBool,
    token: String,
    lifetime: watch::Receiver<()>,
}

impl Callback {
    pub async fn open(
        hub: &Arc<HubState>,
        method: &Method,
        path: &str,
        body: Option<&[u8]>,
    ) -> Option<Self> {
        let path = path.split('?').next()?;
        let input = || serde_json::from_slice::<Value>(body?).ok();
        let feature = match (method, path) {
            (&Method::GET, "/api/v1/memory/refiner/peers" | "/api/v1/memory/refiner/config")
            | (&Method::PUT, "/api/v1/memory/refiner/config")
            | (&Method::POST, "/api/v1/memory/refiner/test") => None,
            (&Method::POST, "/api/v1/memory/refiner/summarize") => Some("summarize"),
            (&Method::POST, "/api/v1/sessiongraph/learning") if input()?["action"] == "preview" => {
                Some("learn")
            }
            (&Method::POST, "/api/v1/sessiongraph/conflicts")
                if input()?["action"] == "preview" =>
            {
                Some("conflicts")
            }
            (&Method::POST, "/api/v1/sessiongraph/vault/consolidate") => {
                let req = input()?;
                if req["dry_run"] != true && req["dryRun"] != true {
                    return None;
                }
                Some("consolidate")
            }
            _ => return None,
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut header = HeaderValue::from_str(&format!("{port} {token}")).ok()?;
        header.set_sensitive(true);
        let (tx, mut rx) = watch::channel(());
        let grant = Arc::new(Grant {
            hub: hub.clone(),
            feature,
            used: AtomicBool::new(false),
            token,
            lifetime: rx.clone(),
        });
        let router = Router::new()
            .route("/api/v1/peers", get(peers))
            .route("/api/v1/review", post(review))
            .layer(middleware::from_fn_with_state(grant.clone(), authorize))
            .with_state(grant);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
        });
        Some(Self {
            header,
            _lifetime: tx,
        })
    }
}

async fn authorize(State(grant): State<Arc<Grant>>, req: Request, next: Next) -> Response {
    let authorized = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .is_some_and(|token| constant_time_eq(token, &grant.token));
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut rx = grant.lifetime.clone();
    tokio::select! {
        biased;
        _ = rx.changed() => StatusCode::GONE.into_response(),
        response = next.run(req) => response,
    }
}

fn local(peer: &PeerProfile) -> bool {
    peer.endpoint == PeerEndpoint::Local
        && !matches!(peer.harness_kind, HarnessKind::Remote | HarnessKind::Cloud)
        && peer.permissions.can_be_called
}

async fn peers(State(grant): State<Arc<Grant>>) -> Result<Json<Vec<Value>>, StatusCode> {
    let hub = &grant.hub;
    let profiles = hub
        .store
        .list_peers()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut out = Vec::new();
    for peer in profiles.into_iter().filter(local) {
        out.push(json!({"id":peer.id, "display_name":peer.display_name,
                        "online":hub.is_peer_online(&peer).await}));
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    peer_id: String,
    prompt: String,
}

// Check the current opt-in at dispatch, not just the earlier configuration
// snapshot used by the sidecar. Nothing from this file leaves the Hub.
fn authorized_timeout(hub: &HubState, feature: &str, peer: &str) -> Option<Duration> {
    let root = hub.asset_paths.flock_home().join("memory");
    let path = root.join("refiner.json");
    check_vault_path(&root, &path).ok()?;
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let config: Value = serde_json::from_slice(&bytes).ok()?;
    let agent = &config["flock_agent"];
    if config["mode"] != "flock_agent"
        || config["features"][feature] != true
        || agent["peer_id"] != peer
    {
        return None;
    }
    let secs = agent.get("timeout_secs").map_or(Some(30), Value::as_u64)?;
    (1..=120).contains(&secs).then(|| Duration::from_secs(secs))
}

async fn review(
    State(grant): State<Arc<Grant>>,
    Json(req): Json<Review>,
) -> Result<Json<String>, StatusCode> {
    let feature = grant.feature.ok_or(StatusCode::FORBIDDEN)?;
    if grant.used.swap(true, Ordering::AcqRel) {
        return Err(StatusCode::CONFLICT);
    }
    let hub = &grant.hub;
    let peer = hub
        .store
        .get_peer(&req.peer_id)
        .ok()
        .flatten()
        .filter(local)
        .ok_or(StatusCode::FORBIDDEN)?;
    if req.prompt.trim().is_empty()
        || req.prompt.len() > 128 * 1024
        || scan_for_secrets(&req.prompt)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !hub.is_peer_online(&peer).await {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // Recheck the local endpoint after discovery yields to other tasks.
    if !hub
        .store
        .get_peer(&peer.id)
        .ok()
        .flatten()
        .is_some_and(|p| local(&p))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let timeout = authorized_timeout(hub, feature, &peer.id).ok_or(StatusCode::FORBIDDEN)?;
    tokio::time::timeout(timeout, async {
        let sent = validate_and_enqueue(
            hub,
            SendMessageRequest {
                from_peer: None,
                from_session: None,
                room_id: None,
                room_title: Some("Memory review (read-only)".into()),
                targets: vec![TargetRoute {
                    peer_id: peer.id.clone(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: req.prompt,
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let mut cursor = sent.message_id.clone();
        loop {
            let page = hub
                .hub_inbox
                .wait_room_messages(
                    &hub.store,
                    &sent.room_id,
                    None,
                    None,
                    Some(&cursor),
                    timeout.as_secs(),
                )
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
            if page.messages.is_empty() {
                return Err(StatusCode::GATEWAY_TIMEOUT);
            }
            for message in page.messages {
                if message.room_id == sent.room_id
                    && message.from_peer == peer.id
                    && message.reply_to.as_deref() == Some(&sent.message_id)
                {
                    return Ok(Json(message.content));
                }
                cursor = message.id;
            }
        }
    })
    .await
    .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
}
