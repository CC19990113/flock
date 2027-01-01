use crate::adapter::InboundMode;
use crate::federation::{DiscoveredLanNode, FederationPairRequest};
use crate::schedule::{ScheduleDeletedPayload, ScheduleRunRecord, ScheduledTask};
use crate::types::{
    Attachment, ChatMessage, DeliveryRecord, GoalDetail, HarnessKind, HarnessTarget, PeerProfile,
    Room, RoomApproval, RunState, SessionRef, TargetRoute,
};
use serde::{Deserialize, Serialize};

fn default_true_bool() -> bool {
    true
}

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
    #[serde(default)]
    pub inbound_mode: InboundMode,
    #[serde(default = "default_true_bool")]
    pub can_push_inbound: bool,
    #[serde(default = "default_true_bool")]
    pub supports_pull_inbox: bool,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub unacked_deliveries: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_poll_at: Option<i64>,
    #[serde(default)]
    pub busy_sessions: usize,
    #[serde(default)]
    pub stalled_sessions: usize,
    #[serde(default)]
    pub remote_waiting_deliveries: usize,
}

pub const DEFAULT_IDLE_SLEEP_MINUTES: u32 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepStatusPayload {
    pub sleeping: bool,
    pub idle_sleep_minutes: u32,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleeping_since: Option<i64>,
    #[serde(default)]
    pub active_blockers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub paused: bool,
    pub uptime_secs: u64,
    pub peers_online: usize,
    pub queued_deliveries: usize,
    pub peers: Vec<PeerStatusSummary>,
    #[serde(default)]
    pub sleeping: bool,
    #[serde(default)]
    pub idle_sleep_minutes: u32,
    #[serde(default)]
    pub remote_waiting_deliveries: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stalled_sessions: Vec<SessionRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_deliveries: Vec<DeliveryRecord>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessActionRequest {
    pub target: HarnessTarget,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamDeltaKind {
    #[default]
    Text,
    Thinking,
    ToolCall,
    ToolResult,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkStepKind {
    Thinking,
    ToolCall,
    ToolResult,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRecordStep {
    pub seq: i64,
    pub time: i64,
    pub kind: WorkStepKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageWorkRecordResponse {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(default)]
    pub steps: Vec<WorkRecordStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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
        #[serde(default)]
        kind: StreamDeltaKind,
        #[serde(default)]
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_input: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room_id: Option<String>,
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
    #[serde(default)]
    pub goals: Vec<GoalDetail>,
    #[serde(default)]
    pub schedules: Vec<ScheduledTask>,
    #[serde(default)]
    pub sleeping: bool,
    #[serde(default)]
    pub idle_sleep_minutes: u32,
    #[serde(default)]
    pub remote_waiting_deliveries: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stalled_sessions: Vec<SessionRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_deliveries: Vec<DeliveryRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalAttentionPayload {
    pub goal_id: String,
    pub goal_title: String,
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamDeltaPayload {
    pub peer_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default)]
    pub kind: StreamDeltaKind,
    #[serde(default)]
    pub delta: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalBlockedPayload {
    pub peer_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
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
    #[serde(default)]
    pub cloud_opt_in_peers: Option<Vec<String>>,
    #[serde(default)]
    pub members: Option<Vec<String>>,
    #[serde(default)]
    pub default_cwd: Option<String>,
    #[serde(default)]
    pub worktree_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_models: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRoomSummaryRequest {
    /// Empty content clears the result. The revision is retained.
    pub content: String,
    #[serde(default)]
    pub source_message_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalDeletedPayload {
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
    pub phase_progress: Option<u8>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandLogEntry {
    #[serde(default)]
    pub seq: i64,
    pub id: String,
    pub timestamp_ms: i64,
    pub command: String,
    pub argv: Vec<String>,
    pub command_line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub source: String,
    pub pid: u32,
    pub exit_code: i32,
    pub ok: bool,
    pub duration_ms: u64,
    #[serde(default)]
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandLogsResponse {
    pub db_path: String,
    pub db_bytes: u64,
    pub total_count: usize,
    #[serde(default)]
    pub filtered_count: usize,
    #[serde(default)]
    pub has_more: bool,
    pub retention_days: u32,
    pub max_cli_entries: usize,
    pub max_hook_entries: usize,
    pub entries: Vec<CommandLogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonLogsResponse {
    pub log_path: String,
    pub lines: Vec<String>,
    pub total_lines: usize,
    #[serde(default)]
    pub matched_lines: usize,
    #[serde(default)]
    pub truncated: bool,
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
    ApprovalRequested(RoomApproval),
    ApprovalResolved(RoomApproval),
    PauseChanged(PauseChangedPayload),
    SleepChanged(SleepStatusPayload),
    SessionGraphProgress(SessionGraphProgressPayload),
    GoalUpdated(GoalDetail),
    GoalAttention(GoalAttentionPayload),
    GoalDeleted(GoalDeletedPayload),
    ScheduleUpdated(ScheduledTask),
    ScheduleDeleted(ScheduleDeletedPayload),
    ScheduleRunRecorded(ScheduleRunRecord),
    CommandLogged(CommandLogEntry),
    CommandLogsCleared,
    FederationUpdated,
    FederationPairRequested(FederationPairRequest),
    FederationLanUpdated(Vec<DiscoveredLanNode>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelOption {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerModelsResponse {
    pub peer_id: String,
    pub harness_kind: HarnessKind,
    pub supports_model_override: bool,
    #[serde(default)]
    pub models: Vec<HarnessModelOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_stream_delta_and_approval_deserialize_compatibly() {
        let old_delta = r#"{"type":"stream_delta","peer_id":"dsh","session_id":"s1","delta":"hello"}"#;
        let msg: WsAdapterMessage = serde_json::from_str(old_delta).expect("old stream_delta");
        match msg {
            WsAdapterMessage::StreamDelta {
                kind,
                delta,
                room_id,
                tool_name,
                ..
            } => {
                assert_eq!(kind, StreamDeltaKind::Text);
                assert_eq!(delta, "hello");
                assert_eq!(room_id, None);
                assert_eq!(tool_name, None);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let old_approval = r#"{"type":"approval_blocked","peer_id":"dsh","session_id":"s1","reason":"confirm"}"#;
        let msg2: WsAdapterMessage =
            serde_json::from_str(old_approval).expect("old approval_blocked");
        match msg2 {
            WsAdapterMessage::ApprovalBlocked {
                room_id, reason, ..
            } => {
                assert_eq!(room_id, None);
                assert_eq!(reason, "confirm");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn extended_stream_delta_and_work_record_roundtrip() {
        let payload = StreamDeltaPayload {
            peer_id: "antigravity".to_string(),
            session_id: "sess-1".to_string(),
            room_id: Some("room-1".to_string()),
            message_id: Some("msg-1".to_string()),
            kind: StreamDeltaKind::ToolCall,
            delta: String::new(),
            call_id: Some("call-9".to_string()),
            tool_name: Some("read_file".to_string()),
            tool_input: Some(r#"{"path":"Cargo.toml"}"#.to_string()),
            tool_output: None,
            is_error: None,
        };
        let encoded = serde_json::to_string(&WsUiEvent::StreamDelta(payload)).unwrap();
        let decoded: WsUiEvent = serde_json::from_str(&encoded).unwrap();
        match decoded {
            WsUiEvent::StreamDelta(p) => {
                assert_eq!(p.kind, StreamDeltaKind::ToolCall);
                assert_eq!(p.tool_name.as_deref(), Some("read_file"));
                assert_eq!(p.room_id.as_deref(), Some("room-1"));
            }
            _ => panic!("expected StreamDelta"),
        }

        let work = MessageWorkRecordResponse {
            available: true,
            source: Some("dsh".to_string()),
            session_id: Some("sess-1".to_string()),
            turn: Some(2),
            steps: vec![WorkRecordStep {
                seq: 10,
                time: 123456,
                kind: WorkStepKind::Thinking,
                text: Some("checking Cargo.toml".to_string()),
                call_id: None,
                tool_name: None,
                tool_input: None,
                tool_output: None,
                is_error: None,
            }],
            note: None,
        };
        let encoded_work = serde_json::to_string(&work).unwrap();
        let decoded_work: MessageWorkRecordResponse = serde_json::from_str(&encoded_work).unwrap();
        assert_eq!(decoded_work, work);

        let legacy_snap = r#"{
            "paused": false,
            "peers": [],
            "sessions": [],
            "rooms": [{"id":"r1","title":"Main","created_at":1,"updated_at":2}],
            "deliveries": []
        }"#;
        let snap: UiSnapshotPayload = serde_json::from_str(legacy_snap).unwrap();
        assert!(snap.goals.is_empty());
        assert_eq!(snap.rooms[0].goal_id, None);

        let attn = GoalAttentionPayload {
            goal_id: "goal-1".to_string(),
            goal_title: "Ship Goal DAG".to_string(),
            room_id: "room-1".to_string(),
            task_id: Some("task-1".to_string()),
            task_title: Some("Schema".to_string()),
            kind: "needs_input".to_string(),
            message: "Which port?".to_string(),
        };
        let ev = WsUiEvent::GoalAttention(attn.clone());
        let ev_json = serde_json::to_string(&ev).unwrap();
        assert!(ev_json.contains("\"type\":\"goal_attention\""));
        let decoded_ev: WsUiEvent = serde_json::from_str(&ev_json).unwrap();
        match decoded_ev {
            WsUiEvent::GoalAttention(p) => assert_eq!(p, attn),
            other => panic!("unexpected variant: {other:?}"),
        }

        let approval = RoomApproval {
            id: "appr-wire-1".to_string(),
            room_id: "room-1".to_string(),
            peer_id: "chatgpt".to_string(),
            session_id: Some("sess-1".to_string()),
            source: crate::types::RoomApprovalSource::Mcp,
            kind: crate::types::RoomApprovalKind::Custom,
            title: "Approve deploy".to_string(),
            detail: "Deploy staging?".to_string(),
            payload_json: None,
            status: crate::types::RoomApprovalStatus::Pending,
            decision_note: None,
            scope: None,
            created_at: 42,
            resolved_at: None,
        };
        let req_ev = WsUiEvent::ApprovalRequested(approval.clone());
        let req_json = serde_json::to_string(&req_ev).unwrap();
        assert!(req_json.contains("\"type\":\"approval_requested\""));
        match serde_json::from_str::<WsUiEvent>(&req_json).unwrap() {
            WsUiEvent::ApprovalRequested(p) => assert_eq!(p, approval),
            other => panic!("unexpected variant: {other:?}"),
        }
        let mut resolved = approval.clone();
        resolved.status = crate::types::RoomApprovalStatus::Approved;
        resolved.scope = Some(crate::types::RoomApprovalScope::Once);
        resolved.resolved_at = Some(99);
        let res_ev = WsUiEvent::ApprovalResolved(resolved.clone());
        let res_json = serde_json::to_string(&res_ev).unwrap();
        assert!(res_json.contains("\"type\":\"approval_resolved\""));
        match serde_json::from_str::<WsUiEvent>(&res_json).unwrap() {
            WsUiEvent::ApprovalResolved(p) => assert_eq!(p, resolved),
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}
