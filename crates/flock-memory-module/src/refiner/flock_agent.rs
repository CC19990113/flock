use super::{AvailablePeer, FlockAgentConfig, RefinerError, client, config, request_json};
use flock_core::{PeerEndpoint, SendMessageRequest, SessionStrategy, TargetRoute};
#[cfg(not(test))]
use flock_sessiongraph::vault::scan_for_secrets;
use reqwest::{
    Client, Method, RequestBuilder,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::Deserialize;
use std::time::Duration;

pub const DEFAULT_FLOCKD_URL: &str = "http://127.0.0.1:47200";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

/// Unauthenticated discovery for local installations accepting loopback callers.
/// Use MemoryRefiner::available_peers when the daemon requires authentication.
pub async fn fetch_available_peers(
    flockd_base_url: &str,
) -> Result<Vec<AvailablePeer>, RefinerError> {
    Daemon::new(flockd_base_url)?.peers().await
}

#[derive(Clone)]
pub(super) struct Daemon {
    base: String,
    headers: HeaderMap,
}

impl Default for Daemon {
    fn default() -> Self {
        Self {
            base: DEFAULT_FLOCKD_URL.into(),
            headers: HeaderMap::new(),
        }
    }
}

// PeerStatusSummary flattens PeerProfile. Never delegate to a remote or
// cloud-pull peer just because its roster entry came from a local daemon.
#[derive(Deserialize)]
struct ListedPeer {
    #[serde(default)]
    endpoint: PeerEndpoint,
    #[serde(flatten)]
    peer: AvailablePeer,
}

impl Daemon {
    pub fn new(base: &str) -> Result<Self, RefinerError> {
        let url = config::endpoint(base, "")?;
        Ok(Self {
            base: url.as_str().trim_end_matches('/').into(),
            headers: HeaderMap::new(),
        })
    }

    pub fn set_auth(
        &mut self,
        mut auth: HeaderValue,
        caller: Option<&str>,
    ) -> Result<(), RefinerError> {
        auth.set_sensitive(true);
        self.headers.insert(AUTHORIZATION, auth);
        self.headers.remove("x-flock-peer");
        if let Some(caller) = caller {
            if !config::valid_id(caller) {
                return Err(RefinerError::InvalidConfig);
            }
            self.headers.insert(
                "x-flock-peer",
                HeaderValue::from_str(caller).map_err(|_| RefinerError::InvalidConfig)?,
            );
        }
        Ok(())
    }

    fn request(&self, client: &Client, method: Method, path: &str) -> RequestBuilder {
        client
            .request(method, format!("{}/api/v1/{path}", self.base))
            .headers(self.headers.clone())
    }

    async fn list(&self, client: &Client) -> Result<Vec<AvailablePeer>, RefinerError> {
        let records: Vec<ListedPeer> =
            request_json(self.request(client, Method::GET, "peers")).await?;
        Ok(records
            .into_iter()
            .filter(|r| {
                matches!(r.endpoint, PeerEndpoint::Local)
                    && config::valid_id(&r.peer.id)
                    && !r.peer.id.eq_ignore_ascii_case("human")
            })
            .map(|r| r.peer)
            .collect())
    }

    pub async fn peers(&self) -> Result<Vec<AvailablePeer>, RefinerError> {
        self.list(&client(DISCOVERY_TIMEOUT)?).await
    }

    async fn ensure_online(&self, client: &Client, peer: &str) -> Result<(), RefinerError> {
        if self
            .list(client)
            .await?
            .iter()
            .any(|p| p.id == peer && p.online)
        {
            Ok(())
        } else {
            Err(RefinerError::PeerOffline)
        }
    }

    pub async fn probe(&self, config: &FlockAgentConfig) -> Result<(), RefinerError> {
        let timeout = DISCOVERY_TIMEOUT.min(Duration::from_secs(config.timeout_secs));
        self.ensure_online(&client(timeout)?, &config.peer_id).await
    }
}

#[derive(Deserialize)]
struct Sent {
    room_id: String,
    message_id: String,
}

#[derive(Deserialize)]
struct WaitResponse {
    room_id: String,
    timed_out: bool,
    messages: Vec<Reply>,
}

#[derive(Deserialize)]
struct Reply {
    room_id: String,
    from_peer: String,
    reply_to: Option<String>,
    content: String,
}

impl Daemon {
    pub async fn complete(
        &self,
        config: &FlockAgentConfig,
        prompt: &str,
        #[cfg(test)] scan_for_secrets: fn(&str) -> bool,
    ) -> Result<String, RefinerError> {
        if scan_for_secrets(prompt) {
            return Err(RefinerError::SecretDetected);
        }
        // One total deadline including discovery, submission and the long poll.
        let timeout = Duration::from_secs(config.timeout_secs);
        let client = client(timeout)?;
        tokio::time::timeout(timeout, async {
            self.ensure_online(&client, &config.peer_id).await?;
            // Omitting room_id lets flockd allocate an isolated room. Do not
            // bind to an existing session, supply a workspace or impersonate a peer.
            let request = SendMessageRequest {
                from_peer: None,
                from_session: None,
                room_id: None,
                room_title: Some("Memory review (read-only)".into()),
                targets: vec![TargetRoute {
                    peer_id: config.peer_id.clone(),
                    session_strategy: SessionStrategy::Auto,
                    model: None,
                }],
                content: prompt.into(),
                reply_to: None,
                attachments: None,
            };
            let sent: Sent = request_json(
                self.request(&client, Method::POST, "messages")
                    .json(&request),
            )
            .await?;
            if !config::valid_id(&sent.room_id) || !config::valid_id(&sent.message_id) {
                return Err(RefinerError::InvalidResponse);
            }
            let path = format!("rooms/{}/wait", sent.room_id);
            let wait: WaitResponse =
                request_json(self.request(&client, Method::GET, &path).query(&[
                    ("after_message_id", &sent.message_id),
                    ("timeout_secs", &config.timeout_secs.to_string()),
                ]))
                .await?;
            if wait.timed_out {
                return Err(RefinerError::Timeout);
            }
            if wait.room_id != sent.room_id {
                return Err(RefinerError::InvalidResponse);
            }
            wait.messages
                .into_iter()
                .find(|m| {
                    m.room_id == sent.room_id
                        && m.from_peer == config.peer_id
                        && m.reply_to.as_deref() == Some(&sent.message_id)
                })
                .map(|m| m.content)
                .ok_or(RefinerError::InvalidResponse)
        })
        .await
        .map_err(|_| RefinerError::Timeout)?
    }
}
