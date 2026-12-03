export type HarnessKind =
  | "antigravity"
  | "dsh_desktop"
  | "claude_code"
  | "codex"
  | "open_code"
  | "gemini_cli"
  | "remote";

export type PeerEndpoint =
  | { kind: "local" }
  | { kind: "remote"; url: string; auth_ref?: string };

export interface PeerPermissions {
  can_be_called: boolean;
  can_initiate: boolean;
  allow_new_session: boolean;
  allow_reuse_session: boolean;
  allowed_callers: string[] | null;
  max_autonomous_hops: number;
  debounce_ms: number;
}

export interface PeerProfile {
  id: string;
  display_name: string;
  harness_kind: HarnessKind;
  capabilities: string[];
  description: string;
  endpoint: PeerEndpoint;
  permissions: PeerPermissions;
}

export interface PeerStatusSummary extends PeerProfile {
  online: boolean;
  active_sessions: number;
  queued_deliveries: number;
}

export type RunState = "idle" | "busy" | "waiting_approval" | "offline";

export interface SessionRef {
  peer_id: string;
  session_id: string;
  title?: string | null;
  workspace_path?: string | null;
  run_state: RunState;
  updated_at: number;
  summary?: string | null;
}

export type SessionStrategy =
  | { kind: "auto" }
  | { kind: "new"; title?: string; cwd?: string }
  | { kind: "existing"; session_id: string };

export interface TargetRoute {
  peer_id: string;
  session_strategy: SessionStrategy;
}

export type DeliveryStatus =
  | "queued"
  | "waiting_idle"
  | "debouncing"
  | "dispatched"
  | "delivered"
  | "failed"
  | "cancelled";

export interface Attachment {
  name: string;
  mime_type?: string | null;
  uri?: string | null;
  text?: string | null;
}

export interface Room {
  id: string;
  title: string;
  created_at: number;
  updated_at: number;
}

export interface ChatMessage {
  id: string;
  room_id: string;
  from_peer: string;
  from_session?: string | null;
  content: string;
  reply_to?: string | null;
  hop_count: number;
  attachments: Attachment[];
  created_at: number;
}

export interface DeliveryRecord {
  id: string;
  message_id: string;
  room_id: string;
  from_peer: string;
  target_peer: string;
  target_session?: string | null;
  session_strategy: SessionStrategy;
  status: DeliveryStatus;
  attempts: number;
  last_error?: string | null;
  debounce_until?: number | null;
  created_at: number;
  updated_at: number;
  delivered_at?: number | null;
}

export interface HealthResponse {
  ok: boolean;
  version: string;
  pid: number;
  paused: boolean;
}

export interface StatusResponse {
  paused: boolean;
  uptime_secs: number;
  peers_online: number;
  queued_deliveries: number;
  peers: PeerStatusSummary[];
}

export interface SendMessageRequest {
  from_peer?: string;
  from_session?: string;
  room_id?: string;
  targets: TargetRoute[];
  content: string;
  reply_to?: string;
  attachments?: Attachment[];
}

export interface SendMessageResponse {
  message_id: string;
  room_id: string;
  deliveries: DeliveryRecord[];
}

export type HarnessTarget = "all" | "antigravity" | "dsh_desktop";

export interface HarnessDetection {
  id: string;
  name: string;
  installed: boolean;
  applied: boolean;
  running: boolean;
  details: string;
  phase2: boolean;
}

export interface ApplyResult {
  target: HarnessTarget;
  dry_run: boolean;
  changed: boolean;
  diff_preview: string;
  backup_path?: string | null;
  needs_restart: boolean;
  message: string;
}

export interface DoctorCheck {
  name: string;
  ok: boolean;
  message: string;
  target?: string | null;
}

export interface DoctorReport {
  checks: DoctorCheck[];
}

export interface UiSnapshotPayload {
  paused: boolean;
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  rooms: Room[];
  deliveries: DeliveryRecord[];
}

export interface StreamDeltaPayload {
  peer_id: string;
  session_id: string;
  room_id?: string | null;
  message_id?: string | null;
  delta: string;
}

export interface ApprovalBlockedPayload {
  peer_id: string;
  session_id: string;
  reason: string;
  request_id?: string | null;
}

export interface PauseChangedPayload {
  paused: boolean;
}

export type WsUiEvent =
  | { type: "snapshot"; payload: UiSnapshotPayload }
  | { type: "peer_updated"; payload: PeerStatusSummary }
  | { type: "session_updated"; payload: SessionRef }
  | { type: "message_created"; payload: ChatMessage }
  | { type: "delivery_updated"; payload: DeliveryRecord }
  | { type: "stream_delta"; payload: StreamDeltaPayload }
  | { type: "approval_blocked"; payload: ApprovalBlockedPayload }
  | { type: "pause_changed"; payload: PauseChangedPayload };
