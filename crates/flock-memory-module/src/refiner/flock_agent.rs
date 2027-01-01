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
    managed: bool,
}

impl Default for Daemon {
    fn default() -> Self {
        Self {
            base: DEFAULT_FLOCKD_URL.into(),
            headers: HeaderMap::new(),
            managed: false,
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
    /// The sidecar's inbound module bearer is never a hub credential. Workers
    /// need their own registered identity, even for local development.
    pub(super) fn for_runtime(
        home: &std::path::Path,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, RefinerError> {
        if let Ok(callback) = crate::server::REFINER_CALLBACK.try_with(|header| {
            Self::managed(header.as_ref().ok_or(RefinerError::Authentication)?)
        }) {
            return callback;
        }
        let get = |name| {
            env(name)
                .map(|value| value.into_string().map_err(|_| RefinerError::InvalidConfig))
                .transpose()
        };
        let addr = get("FLOCK_ADDR")?.unwrap_or_else(|| DEFAULT_FLOCKD_URL.into());
        let mut daemon = if addr.contains("://") {
            Self::new(&addr)?
        } else {
            Self::new(&format!("http://{addr}"))?
        };
        let worker = get("FLOCK_WORKER_PEER")?;
        let caller = worker.as_deref().map(str::trim);
        let credential = if let Some(peer) = caller {
            if !config::valid_peer(peer) {
                return Err(RefinerError::InvalidConfig);
            }
            let token = get("FLOCK_AUTH_TOKEN")?.or_else(|| {
                if daemon.base == DEFAULT_FLOCKD_URL {
                    flock_core::read_auth_token(home)
                } else {
                    None
                }
            });
            Some(token.ok_or(RefinerError::Authentication)?)
        } else {
            // Never implicitly promote a sidecar or CLI process by loading
            // admin.token from disk.
            get("FLOCK_ADMIN_TOKEN")?
        };
        if let Some(token) = credential {
            let token = token.trim();
            if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(RefinerError::Authentication);
            }
            let auth = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| RefinerError::Authentication)?;
            daemon.set_auth(auth, caller)?;
        }
        Ok(daemon)
    }

    pub fn new(base: &str) -> Result<Self, RefinerError> {
        let url = config::endpoint(base, "")?;
        Ok(Self {
            base: url.as_str().trim_end_matches('/').into(),
            headers: HeaderMap::new(),
            managed: false,
        })
    }

    fn managed(header: &HeaderValue) -> Result<Self, RefinerError> {
        let (port, token) = header
            .to_str()
            .ok()
            .and_then(|s| s.split_once(' '))
            .ok_or(RefinerError::InvalidConfig)?;
        let port = port
            .parse::<std::num::NonZeroU16>()
            .map_err(|_| RefinerError::InvalidConfig)?;
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RefinerError::Authentication);
        }
        let mut daemon = Self::new(&format!("http://127.0.0.1:{port}"))?;
        daemon.managed = true;
        daemon.set_auth(
            HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| RefinerError::Authentication)?,
            None,
        )?;
        Ok(daemon)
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
            if !config::valid_peer(caller) {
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

    pub(super) fn bearer(&self) -> Option<&str> {
        self.headers
            .get(AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Bearer ")
    }

    async fn list(&self, client: &Client) -> Result<Vec<AvailablePeer>, RefinerError> {
        let records: Vec<ListedPeer> =
            request_json(self.request(client, Method::GET, "peers")).await?;
        Ok(records
            .into_iter()
            .filter(|r| {
                matches!(r.endpoint, PeerEndpoint::Local)
                    && config::valid_peer(&r.peer.id)
                    && self
                        .headers
                        .get("x-flock-peer")
                        .is_none_or(|peer| peer != r.peer.id.as_str())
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
            if self.managed {
                // The Hub binds this one-shot callback to the initiating
                // operation. It alone selects the room and validates the reply.
                return request_json(
                    self.request(&client, Method::POST, "review")
                        .json(&serde_json::json!({"peer_id":config.peer_id, "prompt":prompt})),
                )
                .await;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::REFINER_CALLBACK;

    #[tokio::test]
    async fn managed_callbacks_never_fall_back_to_operator_credentials() {
        let home = tempfile::tempdir().unwrap();
        let resolve = || Daemon::for_runtime(home.path(), |_| panic!("ambient credential lookup"));
        let token = "b".repeat(64);
        for invalid in [
            None,
            Some(format!("0 {token}")),
            Some(format!("65536 {token}")),
            Some(format!("localhost:123 {token}")),
            Some("123 bad-token".into()),
            Some(format!("123 {token} extra")),
        ] {
            let header = invalid.map(|s| HeaderValue::from_str(&s).unwrap());
            let result = REFINER_CALLBACK.scope(header, async { resolve() }).await;
            assert!(result.is_err());
        }
        let header = HeaderValue::from_str(&format!("4567 {token}")).unwrap();
        let daemon = REFINER_CALLBACK
            .scope(Some(header), async { resolve() })
            .await
            .unwrap();
        assert_eq!(daemon.base, "http://127.0.0.1:4567");
        assert_eq!(daemon.bearer(), Some(token.as_str()));
        assert!(daemon.headers[AUTHORIZATION].is_sensitive());
        assert!(!daemon.headers.contains_key("x-flock-peer"));
        assert!(REFINER_CALLBACK.try_with(|_| ()).is_err());
    }
}
