use chrono::DateTime;
use flock_core::{
    gemini_home, now_unix_ms, now_unix_secs, ChatMessage, FlockError,
    RegisterAntigravityEnvRequest, Result, RunState, SessionRef, WaitInboxResponse,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify, RwLock};

#[derive(Clone)]
pub struct AntigravityEnvEntry {
    pub conversation_id: String,
    pub ls_address: String,
    pub csrf_token: String,
    pub project_id: Option<String>,
    pub registered_at: i64,
}

impl fmt::Debug for AntigravityEnvEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AntigravityEnvEntry")
            .field("conversation_id", &self.conversation_id)
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("project_id", &self.project_id)
            .field("registered_at", &self.registered_at)
            .finish()
    }
}

/// Purely in-memory registry for Antigravity language-server endpoints & CSRF tokens.
/// Never persisted to disk and never logged.
#[derive(Default)]
pub struct AntigravityRegistry {
    entries: RwLock<HashMap<String, AntigravityEnvEntry>>,
    latest_id: RwLock<Option<String>>,
}

impl AntigravityRegistry {
    pub async fn register(&self, req: RegisterAntigravityEnvRequest) {
        let entry = AntigravityEnvEntry {
            conversation_id: req.conversation_id.clone(),
            ls_address: req.ls_address,
            csrf_token: req.csrf_token,
            project_id: req.project_id,
            registered_at: now_unix_ms(),
        };
        let mut map = self.entries.write().await;
        map.insert(req.conversation_id.clone(), entry);
        *self.latest_id.write().await = Some(req.conversation_id);
    }

    pub async fn get(&self, conversation_id: &str) -> Option<AntigravityEnvEntry> {
        self.entries.read().await.get(conversation_id).cloned()
    }

    pub async fn any_entry(&self) -> Option<AntigravityEnvEntry> {
        let latest = self.latest_id.read().await.clone();
        let map = self.entries.read().await;
        if let Some(id) = latest {
            if let Some(entry) = map.get(&id) {
                return Some(entry.clone());
            }
        }
        map.values().next().cloned()
    }

    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }
}

/// Long-poll inbox for `GET /api/v1/adapters/antigravity/wait-inbox`.
#[derive(Default)]
pub struct AntigravityInbox {
    queues: Mutex<HashMap<String, VecDeque<ChatMessage>>>,
    notifiers: Mutex<HashMap<String, Arc<Notify>>>,
    active_waiters: Mutex<HashMap<String, usize>>,
}

impl AntigravityInbox {
    async fn notify_for(&self, session_id: &str) -> Arc<Notify> {
        let mut map = self.notifiers.lock().await;
        map.entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub async fn push_messages(&self, session_id: &str, messages: Vec<ChatMessage>) {
        if messages.is_empty() {
            return;
        }
        {
            let mut queues = self.queues.lock().await;
            let q = queues.entry(session_id.to_string()).or_default();
            for m in messages {
                q.push_back(m);
            }
        }
        let notify = self.notify_for(session_id).await;
        notify.notify_waiters();
    }

    pub async fn has_waiter(&self, session_id: &str) -> bool {
        let map = self.active_waiters.lock().await;
        map.get(session_id).copied().unwrap_or(0) > 0
    }

    pub async fn waiter_session_ids(&self) -> Vec<String> {
        let map = self.active_waiters.lock().await;
        map.iter()
            .filter_map(|(k, v)| if *v > 0 { Some(k.clone()) } else { None })
            .collect()
    }

    async fn drain_session(&self, session_id: &str) -> Vec<ChatMessage> {
        let mut queues = self.queues.lock().await;
        queues
            .get_mut(session_id)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    pub async fn wait_for_messages(
        &self,
        session_id: &str,
        timeout_secs: u64,
    ) -> WaitInboxResponse {
        let immediate = self.drain_session(session_id).await;
        if !immediate.is_empty() {
            return WaitInboxResponse {
                session_id: session_id.to_string(),
                messages: immediate,
                timed_out: false,
            };
        }

        let notify = self.notify_for(session_id).await;
        {
            let mut waiters = self.active_waiters.lock().await;
            *waiters.entry(session_id.to_string()).or_insert(0) += 1;
        }

        let timed_out = tokio::time::timeout(
            Duration::from_secs(timeout_secs.max(1)),
            notify.notified(),
        )
        .await
        .is_err();

        {
            let mut waiters = self.active_waiters.lock().await;
            if let Some(count) = waiters.get_mut(session_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    waiters.remove(session_id);
                }
            }
        }

        let messages = self.drain_session(session_id).await;
        let is_timed_out = timed_out && messages.is_empty();
        WaitInboxResponse {
            session_id: session_id.to_string(),
            messages,
            timed_out: is_timed_out,
        }
    }
}

fn ls_base_url(ls_address: &str) -> String {
    let trimmed = ls_address.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn map_agy_run_state(raw: Option<&str>) -> RunState {
    match raw.unwrap_or("") {
        "RUN_STATE_RUNNING" | "RUN_STATE_CANCELLING" => RunState::Busy,
        "RUN_STATE_IDLE" => RunState::Idle,
        "RUN_STATE_WAITING_APPROVAL" => RunState::WaitingApproval,
        _ => RunState::Idle,
    }
}

fn parse_conversation_to_session(conv: &Value) -> Option<SessionRef> {
    let id = conv.get("id").and_then(|v| v.as_str())?.to_string();
    let title = conv
        .pointer("/annotations/title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let summary = conv
        .pointer("/state/summary")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let run_state = map_agy_run_state(conv.pointer("/state/runState").and_then(|v| v.as_str()));
    let updated_at = conv
        .pointer("/state/updateTime")
        .and_then(|v| v.as_str())
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(now_unix_secs);

    Some(SessionRef {
        peer_id: "antigravity".to_string(),
        session_id: id,
        title: title.or_else(|| summary.clone()),
        workspace_path: None,
        run_state,
        updated_at,
        summary,
    })
}

pub async fn list_conversations(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
) -> Result<Vec<SessionRef>> {
    let url = format!(
        "{}/product.v1.ConversationService/ListConversations",
        ls_base_url(&entry.ls_address)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&json!({
            "pageSize": 50,
            "includeArchived": false
        }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity ListConversations failed: {e}")))?;

    if !resp.status().is_success() {
        let code = resp.status();
        return Err(FlockError::Internal(format!(
            "Antigravity ListConversations returned HTTP {code}"
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid ListConversations JSON: {e}")))?;

    let sessions = body
        .get("conversations")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(parse_conversation_to_session)
                .collect()
        })
        .unwrap_or_default();
    Ok(sessions)
}

pub async fn get_conversation(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
    conversation_id: &str,
) -> Result<SessionRef> {
    let url = format!(
        "{}/product.v1.ConversationService/GetConversation",
        ls_base_url(&entry.ls_address)
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&json!({ "conversationId": conversation_id }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity GetConversation failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "Antigravity GetConversation returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid GetConversation JSON: {e}")))?;

    let conv = body.get("conversation").unwrap_or(&body);
    parse_conversation_to_session(conv)
        .ok_or_else(|| FlockError::Internal("GetConversation response missing id".to_string()))
}

/// Calls `ConversationService/CreateConversation` without touching `model` (Zero-Interference).
pub async fn create_conversation(
    client: &reqwest::Client,
    entry: &AntigravityEnvEntry,
    title: Option<&str>,
    prompt_text: &str,
) -> Result<String> {
    let url = format!(
        "{}/product.v1.ConversationService/CreateConversation",
        ls_base_url(&entry.ls_address)
    );
    let mut payload = serde_json::Map::new();
    if let Some(pid) = entry.project_id.as_deref().filter(|s| !s.is_empty()) {
        payload.insert("projectId".to_string(), json!(pid));
    }
    if let Some(t) = title.filter(|s| !s.is_empty()) {
        payload.insert("title".to_string(), json!(t));
    }
    payload.insert("tags".to_string(), json!(["flock"]));
    payload.insert("prompt".to_string(), json!([{ "text": prompt_text }]));

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &entry.csrf_token)
        .json(&Value::Object(payload))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("Antigravity CreateConversation failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "Antigravity CreateConversation returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("invalid CreateConversation JSON: {e}")))?;

    body.pointer("/conversation/id")
        .or_else(|| body.get("id"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| FlockError::Internal("CreateConversation response missing id".to_string()))
}

/// Fallback scanner reading `$GEMINI_HOME/antigravity/brain/<id>/.system_generated/logs/transcript.jsonl`.
pub fn scan_transcript_sessions_fallback() -> Vec<SessionRef> {
    let brain_dir = gemini_home().join("antigravity").join("brain");
    let Ok(entries) = std::fs::read_dir(&brain_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(conv_id) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let transcript = path
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if !transcript.exists() {
            continue;
        }
        let updated_at = std::fs::metadata(&transcript)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or_else(now_unix_secs);

        out.push(SessionRef {
            peer_id: "antigravity".to_string(),
            session_id: conv_id.to_string(),
            title: None,
            workspace_path: None,
            run_state: RunState::Idle,
            updated_at,
            summary: Some("Detected via transcript.jsonl".to_string()),
        });
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    out.truncate(20);
    out
}
