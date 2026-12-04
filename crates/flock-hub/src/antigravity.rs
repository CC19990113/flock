use chrono::DateTime;
use flock_core::{
    gemini_home, now_unix_ms, now_unix_secs, ChatMessage, FlockError,
    RegisterAntigravityEnvRequest, Result, RunState, SessionRef, StreamDeltaKind,
    StreamDeltaPayload, WaitInboxResponse, WsUiEvent,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Mutex, Notify, RwLock};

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

const AGY_TAIL_POLL_INTERVAL: Duration = Duration::from_millis(350);
const AGY_TAIL_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const AGY_TAIL_MAX_DURATION: Duration = Duration::from_secs(600);

/// Near-real-time tailer for Antigravity `transcript.jsonl`, emitting thinking,
/// tool_calls, and response content to `/ws/ui` only for Flock-initiated turns.
#[derive(Default)]
pub struct AntigravityTailManager {
    active: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl AntigravityTailManager {
    pub fn transcript_path(conversation_id: &str) -> PathBuf {
        gemini_home()
            .join("antigravity")
            .join("brain")
            .join(conversation_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    }

    pub async fn start_tail(
        &self,
        ui_tx: broadcast::Sender<WsUiEvent>,
        conversation_id: String,
        room_id: String,
        message_id: String,
        from_start: bool,
    ) {
        let path = Self::transcript_path(&conversation_id);
        self.start_tail_at_path(ui_tx, conversation_id, room_id, message_id, path, from_start)
            .await;
    }

    pub async fn start_tail_at_path(
        &self,
        ui_tx: broadcast::Sender<WsUiEvent>,
        conversation_id: String,
        room_id: String,
        message_id: String,
        path: PathBuf,
        from_start: bool,
    ) {
        let (tx, mut rx) = watch::channel(false);
        {
            let mut map = self.active.lock().await;
            if let Some(prev) = map.insert(conversation_id.clone(), tx) {
                let _ = prev.send(true);
            }
        }

        let mut offset: u64 = if from_start {
            0
        } else {
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        };

        tokio::spawn(async move {
            let started_at = Instant::now();
            let mut last_activity = Instant::now();

            loop {
                if *rx.borrow() {
                    break;
                }
                if started_at.elapsed() >= AGY_TAIL_MAX_DURATION
                    || last_activity.elapsed() >= AGY_TAIL_IDLE_TIMEOUT
                {
                    break;
                }

                let read_res = read_appended_complete_lines(&path, &mut offset);
                if !read_res.is_empty() {
                    last_activity = Instant::now();
                    for line in read_res {
                        emit_antigravity_line_deltas(
                            &ui_tx,
                            &conversation_id,
                            &room_id,
                            &message_id,
                            &line,
                        );
                    }
                }

                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(AGY_TAIL_POLL_INTERVAL) => {}
                }
            }
        });
    }

    pub async fn stop_tail(&self, conversation_id: &str) {
        let mut map = self.active.lock().await;
        if let Some(tx) = map.remove(conversation_id) {
            let _ = tx.send(true);
        }
    }
}

fn read_appended_complete_lines(path: &PathBuf, offset: &mut u64) -> Vec<String> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let len = meta.len();
    if len < *offset {
        *offset = 0;
    }
    if len == *offset {
        return Vec::new();
    }

    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }

    let to_read = (len - *offset).min(1024 * 1024) as usize;
    let mut buf = vec![0u8; to_read];
    let Ok(n) = file.read(&mut buf) else {
        return Vec::new();
    };
    if n == 0 {
        return Vec::new();
    }
    buf.truncate(n);

    // Advance offset ONLY through the last newline so partial writes wait for next poll.
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        return Vec::new();
    };
    let consumed = last_nl + 1;
    *offset += consumed as u64;

    String::from_utf8_lossy(&buf[..consumed])
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

fn emit_antigravity_line_deltas(
    ui_tx: &broadcast::Sender<WsUiEvent>,
    conversation_id: &str,
    room_id: &str,
    message_id: &str,
    line: &str,
) {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");

    let send_delta = |kind: StreamDeltaKind,
                      delta: String,
                      call_id: Option<String>,
                      tool_name: Option<String>,
                      tool_input: Option<String>,
                      tool_output: Option<String>,
                      is_error: Option<bool>| {
        let _ = ui_tx.send(WsUiEvent::StreamDelta(StreamDeltaPayload {
            peer_id: "antigravity".to_string(),
            session_id: conversation_id.to_string(),
            room_id: Some(room_id.to_string()),
            message_id: Some(message_id.to_string()),
            kind,
            delta,
            call_id,
            tool_name,
            tool_input,
            tool_output,
            is_error,
        }));
    };

    match ev_type {
        "PLANNER_RESPONSE" => {
            if let Some(thinking) = val.get("thinking").and_then(Value::as_str) {
                if !thinking.trim().is_empty() {
                    send_delta(
                        StreamDeltaKind::Thinking,
                        thinking.to_string(),
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                }
            }
            if let Some(calls) = val.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let name = call
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let call_id = call
                        .get("id")
                        .or_else(|| call.get("call_id"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let input = call
                        .get("args")
                        .or_else(|| call.get("arguments"))
                        .and_then(|v| {
                            if v.is_null() {
                                None
                            } else if let Some(s) = v.as_str() {
                                Some(s.to_string())
                            } else {
                                serde_json::to_string(v).ok()
                            }
                        });
                    send_delta(
                        StreamDeltaKind::ToolCall,
                        String::new(),
                        call_id,
                        Some(name),
                        input,
                        None,
                        None,
                    );
                }
            }
            if let Some(content) = val.get("content").and_then(Value::as_str) {
                if !content.trim().is_empty() {
                    send_delta(
                        StreamDeltaKind::Text,
                        content.to_string(),
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                }
            }
        }
        "TOOL_RESULT" | "tool_response" => {
            let output = val
                .get("output")
                .or_else(|| val.get("content"))
                .or_else(|| val.get("result"))
                .map(|v| {
                    if let Some(s) = v.as_str() {
                        s.to_string()
                    } else {
                        serde_json::to_string(v).unwrap_or_default()
                    }
                })
                .unwrap_or_default();
            if !output.trim().is_empty() {
                let call_id = val
                    .get("call_id")
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let tool_name = val
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_error = val.get("is_error").and_then(Value::as_bool);
                send_delta(
                    StreamDeltaKind::ToolResult,
                    String::new(),
                    call_id,
                    tool_name,
                    None,
                    Some(output),
                    is_error,
                );
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn tail_manager_emits_steps_across_partial_writes_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            "{\"step_index\":0,\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"old\",\"content\":\"old\"}\n",
        )
        .unwrap();

        let (ui_tx, mut ui_rx) = broadcast::channel(32);
        let mgr = AntigravityTailManager::default();
        mgr.start_tail_at_path(
            ui_tx,
            "conv-tail-1".to_string(),
            "room-7".to_string(),
            "msg-origin".to_string(),
            path.clone(),
            false,
        )
        .await;

        tokio::time::sleep(Duration::from_millis(80)).await;

        // Write a partial line first, then finish the line.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(b"{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"check git\",")
                .unwrap();
            f.flush().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(420)).await;
        assert!(
            ui_rx.try_recv().is_err(),
            "partial line must not emit or advance past incomplete JSON"
        );

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(
                b"\"tool_calls\":[{\"name\":\"run_command\",\"args\":{\"CommandLine\":\"git status\"}}],\"content\":\"Clean\"}\n",
            )
            .unwrap();
            f.flush().unwrap();
        }

        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && received.len() < 3 {
            if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(500), ui_rx.recv()).await
            {
                if let WsUiEvent::StreamDelta(p) = ev {
                    received.push(p);
                }
            }
        }

        mgr.stop_tail("conv-tail-1").await;

        assert_eq!(received.len(), 3);
        assert_eq!(received[0].kind, StreamDeltaKind::Thinking);
        assert_eq!(received[0].delta, "check git");
        assert_eq!(received[0].room_id.as_deref(), Some("room-7"));
        assert_eq!(received[1].kind, StreamDeltaKind::ToolCall);
        assert_eq!(received[1].tool_name.as_deref(), Some("run_command"));
        assert_eq!(received[2].kind, StreamDeltaKind::Text);
        assert_eq!(received[2].delta, "Clean");
    }
}
