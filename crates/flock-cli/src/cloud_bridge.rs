//! A CloudPull client. It never opens the Hub database or uses local admin credentials.
mod orca;

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand, ValueEnum};
use flock_core::{
    CloudInboxAckResponse, CloudInboxItem, CloudInboxResponse, CloudReplyResponse,
    atomic_write_bytes, flock_home, now_unix_secs,
};
use reqwest::{Client, RequestBuilder, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Args)]
pub(crate) struct BridgeArgs {
    /// CloudPull peer ID (defaults to the provider name).
    #[arg(long, global = true)]
    peer: Option<String>,
    /// Check once without waiting and process at most one delivery.
    #[arg(long, global = true)]
    once: bool,
    #[command(subcommand)]
    provider: Provider,
}

#[derive(Subcommand)]
enum Provider {
    /// Connect a GPTBots.ai agent using GPTBOTS_API_KEY.
    Gptbots {
        /// Data center selected by the GPTBots organization.
        #[arg(long, value_enum, default_value = "sg")]
        region: Region,
    },
    /// Connect the xAI Grok Responses API using XAI_API_KEY.
    Grok {
        /// Model ID available to your xAI account.
        #[arg(long)]
        model: String,
        /// Store responses at xAI and continue each room via previous_response_id.
        #[arg(long)]
        remember: bool,
    },
    /// Forward one room to a dedicated, existing Orca Chat via its local CLI.
    Orca {
        /// Flock room ID allowed to reach this chat.
        #[arg(long)]
        room: String,
        /// Orca Chat session ID from 'orca agent list --json'.
        #[arg(long)]
        session: String,
        /// Path to the Orca CLI (defaults to orca-ide on Linux, orca elsewhere).
        #[arg(long)]
        executable: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Region {
    Sg,
    Jp,
    Th,
}

enum Agent {
    GptBots(Api),
    Grok {
        api: Api,
        model: String,
        remember: bool,
    },
    Orca(orca::Chat),
}

struct Api {
    endpoint: String,
    key: String,
}

fn secret(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .with_context(|| format!("supply {name} via the bridge process environment"))
}

impl Provider {
    fn agent(self) -> Result<Agent> {
        match self {
            Self::Gptbots { region } => {
                let dc = match region {
                    Region::Sg => "sg",
                    Region::Jp => "jp",
                    Region::Th => "th",
                };
                Ok(Agent::GptBots(Api {
                    endpoint: format!("https://api-{dc}.gptbots.ai"),
                    key: secret("GPTBOTS_API_KEY")?,
                }))
            }
            Self::Grok { model, remember } => {
                ensure!(!model.trim().is_empty(), "missing xAI model ID");
                Ok(Agent::Grok {
                    api: Api {
                        endpoint: "https://api.grok.com".into(),
                        key: secret("XAI_API_KEY")?,
                    },
                    model,
                    remember,
                })
            }
            Self::Orca {
                room,
                session,
                executable,
            } => Ok(Agent::Orca(orca::Chat::new(room, session, executable)?)),
        }
    }
}

impl Agent {
    fn default_peer(&self) -> &'static str {
        match self {
            Self::GptBots(_) => "gptbots",
            Self::Grok { .. } => "grok-api",
            Self::Orca(_) => "orca",
        }
    }

    // A peer identifies one provider account/agent across credential rotations.
    fn state_id(&self, peer_key: &str) -> String {
        match self {
            Self::GptBots(api) => id_for(&[peer_key, "gptbots", &api.endpoint]),
            Self::Grok { api, model, .. } => id_for(&[peer_key, "grok", &api.endpoint, model]),
            Self::Orca(chat) => id_for(&[peer_key, &chat.room, &chat.session]),
        }
    }

    // Run under the per-Hub/peer lock. Only migrate an exact legacy match for the
    // current credential. Other files may belong to unrelated accounts or peers.
    fn load_state(&self, dir: &Path, peer_key: &str) -> Result<(PathBuf, State)> {
        let path = dir.join(format!("{}.json", self.state_id(peer_key)));
        let decode = |bytes: &[u8]| serde_json::from_slice(bytes).context("invalid bridge state");
        match fs::read(&path) {
            Ok(bytes) => return Ok((path, decode(&bytes)?)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let legacy = match self {
            Self::GptBots(api) => id_for(&[peer_key, &api.endpoint, &api.key]),
            Self::Grok { api, model, .. } => id_for(&[peer_key, &api.endpoint, &api.key, model]),
            Self::Orca(_) => return Ok((path, State::default())),
        };
        let old = dir.join(format!("{legacy}.json"));
        match fs::read(&old) {
            Ok(bytes) => {
                let state = decode(&bytes)?;
                fs::rename(old, &path).context("could not migrate bridge state")?;
                Ok((path, state))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((path, State::default())),
            Err(err) => Err(err.into()),
        }
    }
}

const GROK_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;

// Avoid retrying an unrelated 4xx without context. Never log the provider's error body.
fn stale_grok_response(status: u16, body: &Value) -> bool {
    if !matches!(status, 400 | 404 | 410 | 422) {
        return false;
    }
    let error = body.get("error").filter(|e| e.is_object()).unwrap_or(body);
    let code = error["code"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        code.as_str(),
        "response_not_found"
            | "response_expired"
            | "previous_response_not_found"
            | "previous_response_id_not_found"
            | "previous_response_expired"
            | "previous_response_id_expired"
            | "invalid_previous_response_id"
    ) {
        return true;
    }
    let message = error["message"]
        .as_str()
        .or_else(|| error["error"].as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let previous = error["param"] == "previous_response_id"
        || message.contains("previous_response_id")
        || message.contains("previous response");
    previous
        && (matches!(code.as_str(), "not_found" | "expired")
            || [
                "not found",
                "expired",
                "does not exist",
                "no longer available",
            ]
            .iter()
            .any(|reason| message.contains(reason)))
}

// Clear pending_ack only when the Hub explicitly confirms this exact delivery ID
// no longer exists or is already in a terminal status (cancelled/failed).
// Never clear on auth errors, unknown target_peer, or transient server errors.
fn permanent_ack_error(status: u16, body: &Value, delivery_id: &str) -> bool {
    let Some(msg) = body.get("error").and_then(Value::as_str) else {
        return false;
    };
    match status {
        404 => msg.contains(&format!("unknown delivery '{delivery_id}'")),
        400 => msg.contains(&format!("delivery '{delivery_id}' is in terminal status")),
        _ => false,
    }
}

// Never include remote error bodies, prompts or authorization headers in diagnostics.
async fn request<T: DeserializeOwned>(req: RequestBuilder, operation: &str) -> Result<T> {
    let resp = req
        .send()
        .await
        .with_context(|| format!("{operation} request failed"))?;
    ensure!(
        resp.status().is_success(),
        "{operation} returned HTTP {}",
        resp.status()
    );
    resp.json()
        .await
        .with_context(|| format!("invalid {operation} response"))
}

impl Api {
    fn post(&self, client: &Client, path: &str, body: Value) -> RequestBuilder {
        client
            .post(format!("{}{path}", self.endpoint))
            .bearer_auth(&self.key)
            .json(&body)
    }

    async fn create_conversation(&self, client: &Client, user: &str) -> Result<String> {
        let result: Value = request(
            self.post(client, "/v1/conversation", json!({"user_id": user})),
            "GPTBots create conversation",
        )
        .await?;
        Ok(result["conversation_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .context("GPTBots did not return a conversation ID")?
            .to_owned())
    }

    async fn gptbots_answer(
        &self,
        client: &Client,
        conversation: &str,
        prompt: &str,
    ) -> Result<String> {
        let result: Value = request(
            self.post(
                client,
                "/v2/conversation/message",
                json!({
                    "conversation_id": conversation, "response_mode": "blocking",
                    "messages": [{"role": "user", "content": [{"type": "text", "text": prompt}]}]
                }),
            )
            .timeout(Duration::from_secs(150)),
            "GPTBots send message",
        )
        .await?;
        ensure!(
            result["conversation_id"] == conversation,
            "GPTBots conversation mismatch"
        );
        let answer = result["output"]
            .as_array()
            .context("GPTBots did not return output")?
            .iter()
            .filter_map(|part| part["content"]["text"].as_str())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        ensure!(!answer.is_empty(), "GPTBots did not return a text reply");
        Ok(answer)
    }

    // None means only the supplied previous_response_id was rejected as stale.
    async fn grok_response(
        &self,
        client: &Client,
        model: &str,
        prompt: &str,
        previous: Option<&str>,
        remember: bool,
    ) -> Result<Option<Value>> {
        let mut body = json!({
            "model": model, "store": remember,
            "input": [{"role":"user","content":prompt}]
        });
        if let Some(id) = previous {
            body["previous_response_id"] = json!(id);
        }
        let response = self
            .post(client, "/v1/responses", body)
            .timeout(Duration::from_secs(180))
            .send()
            .await
            .context("Grok response request failed")?;
        let status = response.status();
        if !status.is_success() {
            if previous.is_some()
                && status.is_client_error()
                && let Ok(body) = response.json::<Value>().await
                && stale_grok_response(status.as_u16(), &body)
            {
                return Ok(None);
            }
            anyhow::bail!("Grok response returned HTTP {status}");
        }
        Ok(Some(
            response.json().await.context("invalid Grok response")?,
        ))
    }

    fn grok_answer(result: Value, remember: bool) -> Result<(String, Option<String>)> {
        ensure!(
            result["status"] == "completed",
            "Grok response did not complete"
        );
        let answer = result["output"]
            .as_array()
            .context("Grok did not return output")?
            .iter()
            .filter(|part| part["type"] == "message" && part["role"] == "assistant")
            .filter_map(|part| part["content"].as_array())
            .flatten()
            .filter(|item| item["type"] == "output_text")
            .filter_map(|item| item["text"].as_str())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        ensure!(!answer.is_empty(), "Grok did not return a text reply");
        let next = if remember {
            Some(
                result["id"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .context("missing Grok response ID")?
                    .to_owned(),
            )
        } else {
            None
        };
        Ok((answer, next))
    }
}

// Only conversation IDs and a receipt awaiting ACK are persisted. Replies stay in memory.
#[derive(Default, Serialize, Deserialize)]
struct State {
    rooms: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    grok_expires_at: HashMap<String, i64>,
    pending_ack: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    orca_requests: HashMap<String, orca::Request>,
}

struct Bridge {
    client: Client,
    hub: String,
    token: String,
    peer: String,
    agent: Agent,
    state_file: PathBuf,
    state: State,
}

fn id_for(parts: &[&str]) -> String {
    let hash = Sha256::digest(parts.join("\0").as_bytes());
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn hub_url(base: &str) -> Result<String> {
    let url = Url::parse(base).context("invalid Flock URL")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        url.has_host()
            && (url.scheme() == "https" || (local && url.scheme() == "http"))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "use a clean HTTPS Flock URL or loopback HTTP URL"
    );
    Ok(format!(
        "{}/api/v1/federation",
        url.as_str().trim_end_matches('/')
    ))
}

impl Bridge {
    fn save(&self) -> Result<()> {
        atomic_write_bytes(
            &self.state_file,
            &serde_json::to_vec(&self.state)?,
            None,
            true,
        )?;
        Ok(())
    }

    async fn acknowledge(&mut self) -> Result<()> {
        let Some(id) = self.state.pending_ack.clone() else {
            return Ok(());
        };
        let resp = self
            .client
            .post(format!("{}/inbox/ack", self.hub))
            .bearer_auth(&self.token)
            .json(&json!({"target_peer": self.peer, "delivery_id": id}))
            .send()
            .await
            .context("Flock ACK request failed")?;
        let status = resp.status();
        if !status.is_success() {
            if matches!(status.as_u16(), 400 | 404)
                && let Ok(body) = resp.json::<Value>().await
                && permanent_ack_error(status.as_u16(), &body, &id)
            {
                eprintln!(
                    "Clearing obsolete pending ACK for delivery {id} (HTTP {})",
                    status.as_u16()
                );
                self.state.pending_ack = None;
                return self.save();
            }
            anyhow::bail!("Flock ACK returned HTTP {status}");
        }
        let result: CloudInboxAckResponse =
            resp.json().await.context("invalid Flock ACK response")?;
        ensure!(
            result.acked_ids.contains(&id) || result.already_delivered_ids.contains(&id),
            "Flock did not acknowledge the delivery"
        );
        self.state.pending_ack = None;
        self.save()
    }

    async fn receive(&self, once: bool) -> Result<Option<CloudInboxItem>> {
        let inbox: CloudInboxResponse = request(
            self.client
                .get(format!("{}/inbox", self.hub))
                .bearer_auth(&self.token)
                .query(&[
                    ("target_peer", self.peer.as_str()),
                    ("limit", "1"),
                    ("lease_ms", "300000"),
                    ("wait_ms", if once { "0" } else { "25000" }),
                ]),
            "Flock inbox",
        )
        .await?;
        ensure!(
            inbox.peer_id == self.peer,
            "use the canonical CloudPull peer ID"
        );
        Ok(inbox.items.into_iter().next())
    }

    async fn deliver(&mut self, item: CloudInboxItem) -> Result<()> {
        ensure!(item.target_peer == self.peer, "unexpected inbox target");
        let mut prompt = item.content;
        for attachment in item.attachments {
            if let Some(text) = attachment.text {
                prompt.push_str("\n\n");
                prompt.push_str(&text);
            }
        }
        // A new lease cannot fix these inputs. Record the reason locally without
        // disclosing any room content or replying into an unconfigured room.
        let skip = match &self.agent {
            Agent::Orca(chat) if item.room_id != chat.room => {
                Some("outside the configured Orca room")
            }
            _ if prompt.trim().is_empty() => Some("no text or inline text attachment"),
            _ => None,
        };
        if let Some(reason) = skip {
            eprintln!("Skipping cloud delivery {} ({reason})", item.delivery_id);
            return self.finish_delivery(item.delivery_id).await;
        }
        let room = id_for(&[&self.hub, &self.peer, &item.room_id]);
        let (answer, next_response) = match &self.agent {
            Agent::GptBots(api) => {
                if !self.state.rooms.contains_key(&room) {
                    let id = api.create_conversation(&self.client, &room).await?;
                    self.state.rooms.insert(room.clone(), id);
                    self.save()?;
                }
                (
                    api.gptbots_answer(&self.client, &self.state.rooms[&room], &prompt)
                        .await?,
                    None,
                )
            }
            Agent::Grok {
                api,
                model,
                remember,
            } => {
                let previous = self.state.rooms.get(&room).filter(|_| *remember).cloned();
                let expired = self
                    .state
                    .grok_expires_at
                    .get(&room)
                    .is_some_and(|&expiry| expiry <= now_unix_secs());
                // Both attempts share one time budget inside the 300-second lease.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
                let respond = |id| {
                    tokio::time::timeout_at(
                        deadline,
                        api.grok_response(&self.client, model, &prompt, id, *remember),
                    )
                };
                let result = if previous.is_some() && expired {
                    None
                } else {
                    respond(previous.as_deref())
                        .await
                        .context("Grok response timed out")??
                };
                let result = match result {
                    Some(value) => value,
                    None => {
                        self.state.rooms.remove(&room);
                        self.state.grok_expires_at.remove(&room);
                        self.save()?;
                        eprintln!(
                            "Previous Grok response unavailable, starting a new conversation"
                        );
                        respond(None)
                            .await
                            .context("Grok response timed out")??
                            .context("missing fresh Grok response")?
                    }
                };
                Api::grok_answer(result, *remember)?
            }
            Agent::Orca(chat) => {
                let text = format!("[Flock {}]\n{}", id_for(&[&item.delivery_id]), prompt);
                let receipt = match self.state.orca_requests.get(&item.delivery_id) {
                    Some(orca::Request::Accepted(_)) => None,
                    Some(orca::Request::Unconfirmed { retry_request }) => {
                        Some(chat.send(&text, Some(retry_request)).await?)
                    }
                    None => Some(chat.send(&text, None).await?),
                };
                if let Some(receipt) = receipt {
                    self.state
                        .orca_requests
                        .insert(item.delivery_id.clone(), receipt);
                    self.save()?;
                }
                let orca::Request::Accepted(request_id) =
                    &self.state.orca_requests[&item.delivery_id]
                else {
                    anyhow::bail!(
                        "Orca send outcome unknown, will retry the receipt on redelivery"
                    );
                };
                (chat.wait_and_read(request_id, &text).await?, None)
            }
        };
        let reply: CloudReplyResponse = request(
            self.client
                .post(format!("{}/reply", self.hub))
                .bearer_auth(&self.token)
                .json(
                    &json!({"room_id": item.room_id, "reply_to": item.message_id,
                    "from_peer": self.peer, "content": answer}),
                ),
            "Flock reply",
        )
        .await?;
        ensure!(
            reply.room_id == item.room_id && reply.from_peer == self.peer,
            "unexpected Flock reply receipt"
        );
        if let Some(next) = next_response {
            self.state
                .grok_expires_at
                .insert(room.clone(), now_unix_secs() + GROK_RETENTION_SECS);
            self.state.rooms.insert(room, next);
        }
        self.finish_delivery(item.delivery_id).await
    }

    async fn finish_delivery(&mut self, delivery_id: String) -> Result<()> {
        self.state.orca_requests.remove(&delivery_id);
        self.state.pending_ack = Some(delivery_id);
        self.save()?;
        self.acknowledge().await
    }
}

pub(crate) async fn run(args: BridgeArgs, base: &str) -> Result<()> {
    let hub = hub_url(base)?;
    let token = secret("FLOCK_CLOUD_TOKEN")?;
    let agent = args.provider.agent()?;
    let peer = args.peer.unwrap_or_else(|| agent.default_peer().into());
    ensure!(!peer.trim().is_empty(), "missing peer ID");
    let dir = flock_home().join("cloud-bridge");
    fs::create_dir_all(&dir)?;
    let key = id_for(&[&hub, &peer]);
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{key}.lock")))?;
    lock.try_lock()
        .context("another bridge is already running for this peer")?;
    let (state_file, state) = agent.load_state(&dir, &key)?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(35))
        .build()?;
    let mut bridge = Bridge {
        client,
        hub,
        token,
        peer,
        agent,
        state_file,
        state,
    };
    let mut delay = 1;
    loop {
        let result = async {
            bridge.acknowledge().await?;
            if let Some(item) = bridge.receive(args.once).await? {
                bridge.deliver(item).await?;
                eprintln!("Cloud delivery acknowledged");
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if args.once {
            return result;
        }
        match result {
            Ok(()) => delay = 1,
            Err(err) => {
                eprintln!("{err:#}. Retrying in {delay}s");
                tokio::time::sleep(Duration::from_secs(delay)).await;
                delay = (delay * 2).min(60);
            }
        }
    }
}

#[cfg(test)]
mod tests;
