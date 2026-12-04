use crate::types::{
    Attachment, ChatMessage, DeliveryRecord, HarnessTarget, PeerProfile, Room, RunState,
    SessionRef, TargetRoute,
};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub pid: u32,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatusSummary {
    #[serde(flatten)]
    pub profile: PeerProfile,
    pub online: bool,
    pub active_sessions: usize,
    pub queued_deliveries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub paused: bool,
    pub uptime_secs: u64,
    pub peers_online: usize,
    pub queued_deliveries: usize,
    pub peers: Vec<PeerStatusSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageRequest {
    #[serde(default)]
    pub from_peer: Option<String>,
    #[serde(default)]
    pub from_session: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub room_title: Option<String>,
    pub targets: Vec<TargetRoute>,
    pub content: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub attachments: Option<Vec<Attachment>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageResponse {
    pub message_id: String,
    pub room_id: String,
    pub deliveries: Vec<DeliveryRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessActionRequest {
    pub target: HarnessTarget,
    #[serde(default)]
    pub dry_run: bool,
}

/// Registered in-memory ONLY in flockd; never written to disk or logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct RegisterAntigravityEnvRequest {
    pub conversation_id: String,
    pub ls_address: String,
    pub csrf_token: String,
    #[serde(default)]
    pub project_id: Option<String>,
}

impl fmt::Debug for RegisterAntigravityEnvRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterAntigravityEnvRequest")
            .field("conversation_id", &self.conversation_id)
            .field("ls_address", &self.ls_address)
            .field("csrf_token", &"[REDACTED]")
            .field("project_id", &self.project_id)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitInboxResponse {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub timed_out: bool,
}

/// WebSocket protocol for `/ws/adapter/:peer_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsAdapterMessage {
    Hello {
        peer_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adapter_version: Option<String>,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    SessionsSnapshot {
        peer_id: String,
        sessions: Vec<SessionRef>,
    },
    SessionStateChanged {
        peer_id: String,
        session_id: String,
        run_state: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    StreamDelta {
        peer_id: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        delta: String,
    },
    TurnCompleted {
        peer_id: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room_id: Option<String>,
        content: String,
    },
    ApprovalBlocked {
        peer_id: String,
        session_id: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    RpcRequest {
        id: String,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    RpcResponse {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Ping {
        ts: i64,
    },
    Pong {
        ts: i64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiSnapshotPayload {
    pub paused: bool,
    pub peers: Vec<PeerStatusSummary>,
    pub sessions: Vec<SessionRef>,
    pub rooms: Vec<crate::types::Room>,
    pub deliveries: Vec<DeliveryRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamDeltaPayload {
    pub peer_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub delta: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalBlockedPayload {
    pub peer_id: String,
    pub session_id: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRoomRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsBatchPayload {
    pub peer_id: String,
    pub sessions: Vec<SessionRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomDeletedPayload {
    pub id: String,
}

fn default_true_fn() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphSourceDiscovery {
    pub source: String,
    pub display_name: String,
    pub root_path: String,
    pub available: bool,
    pub session_count: usize,
    pub total_bytes: u64,
    #[serde(default)]
    pub workspaces_sample: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphSourceProgress {
    pub source: String,
    pub discovered: usize,
    pub processed: usize,
    pub entries: usize,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphProgressPayload {
    pub run_id: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_session_id: Option<String>,
    pub total_sessions: usize,
    pub processed_sessions: usize,
    pub entries_indexed: usize,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub per_source: Vec<SessionGraphSourceProgress>,
    #[serde(default)]
    pub recent_items: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphSetupResponse {
    pub initialized: bool,
    pub enabled_sources: Vec<String>,
    pub updated_at: i64,
    pub syncing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<SessionGraphProgressPayload>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGraphSyncRequest {
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub force: bool,
    #[serde(default = "default_true_fn")]
    pub save_setup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PauseChangedPayload {
    pub paused: bool,
}

/// WebSocket protocol for `/ws/ui`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum WsUiEvent {
    Snapshot(UiSnapshotPayload),
    PeerUpdated(PeerStatusSummary),
    SessionUpdated(SessionRef),
    SessionsBatch(SessionsBatchPayload),
    MessageCreated(ChatMessage),
    RoomUpdated(Room),
    RoomDeleted(RoomDeletedPayload),
    DeliveryUpdated(DeliveryRecord),
    StreamDelta(StreamDeltaPayload),
    ApprovalBlocked(ApprovalBlockedPayload),
    PauseChanged(PauseChangedPayload),
    SessionGraphProgress(SessionGraphProgressPayload),
}
