import type { MemoryRetrieval, MemoryScoreBreakdown } from "./components/memory/memoryModelApi";

export type HarnessKind =
  | "antigravity"
  | "dsh_desktop"
  | "chatgpt"
  | "claude"
  | "grok"
  | "codebuddy_cn"
  | "zcode"
  | "qoder"
  | "kimi"
  | "pi"
  | "remote"
  | "cloud";

export type PeerEndpoint =
  | { kind: "local" }
  | {
      kind: "remote";
      url: string;
      auth_ref?: string | null;
      remote_hub_id?: string | null;
      remote_peer_id?: string | null;
      remote_harness_kind?: HarnessKind | null;
    }
  | {
      kind: "cloud_pull";
      node_id?: string;
      token_id?: string;
    };

export type DispatchPreference = "app_first" | "app_only" | "cli_only";

export type CodexPermissionMode = "default" | "never" | "approve_for_me" | "dangerously_bypass";

export type ElicitationPolicy =
  | "approve_computer_use"
  | "approve_all"
  | "deny_all";

export type InboundMode = "push_gui" | "push_cli" | "pull_inbox";

export interface PeerPermissions {
  can_be_called: boolean;
  can_initiate: boolean;
  allow_new_session: boolean;
  allow_reuse_session: boolean;
  allowed_callers: string[] | null;
  max_autonomous_hops: number;
  debounce_ms: number;
  max_retries?: number;
  retry_backoff_ms?: number;
  dispatch_preference?: DispatchPreference;
  elicitation_policy?: ElicitationPolicy;
  skip_permissions?: boolean;
  codex_permission_mode?: CodexPermissionMode | null;
}

export interface PeerProfile {
  id: string;
  display_name: string;
  aliases?: string[];
  harness_kind: HarnessKind;
  capabilities: string[];
  description: string;
  endpoint: PeerEndpoint;
  permissions: PeerPermissions;
}

export interface PeerStatusSummary extends PeerProfile {
  remote_node_id?: string;
  online: boolean;
  active_sessions: number;
  queued_deliveries: number;
  inbound_mode?: InboundMode;
  can_push_inbound?: boolean;
  supports_pull_inbox?: boolean;
  busy?: boolean;
  unacked_deliveries?: number;
  last_poll_at?: number;
  busy_sessions?: number;
  stalled_sessions?: number;
  remote_waiting_deliveries?: number;
}

export type RunState = "idle" | "busy" | "waiting_approval" | "offline";

export interface SessionRef {
  peer_id: string;
  session_id: string;
  title?: string | null;
  workspace_path?: string | null;
  projection?: { projection_id: string; base_revision: string } | null;
  run_state: RunState;
  updated_at: number;
  summary?: string | null;
  stalled?: boolean;
  busy_since?: number | null;
}

export type SessionStrategy =
  | { kind: "auto" }
  | { kind: "new"; title?: string; cwd?: string }
  | { kind: "existing"; session_id: string; fallback_to_new?: boolean };

export interface TargetRoute {
  peer_id: string;
  session_strategy: SessionStrategy;
  model?: string | null;
}

export interface HarnessModelOption {
  id: string;
  label?: string | null;
  provider?: string | null;
}

export interface PeerModelsResponse {
  peer_id: string;
  harness_kind: HarnessKind;
  supports_model_override: boolean;
  models: HarnessModelOption[];
  default_model?: string | null;
  source?: string | null;
}

export interface PeerWorkspaceOption {
  workspace: string;
  sessions?: number;
  lastAt?: number;
  registered?: boolean;
}

export type ScheduleTrigger =
  | { kind: "once"; run_at_ms: number }
  | { kind: "interval"; every_secs: number }
  | { kind: "cron"; expr: string; timezone?: string | null };

export type ScheduleRoomMode = "reuse_bound_room" | "new_room_per_run";
export type ScheduleRunStatus = "succeeded" | "partial" | "failed" | "skipped_paused";

export interface CreateScheduleRequest {
  name: string;
  enabled?: boolean;
  trigger: ScheduleTrigger;
  prompt: string;
  targets: TargetRoute[];
  room_mode?: ScheduleRoomMode;
  room_id?: string | null;
  default_cwd?: string | null;
}

export interface UpdateScheduleRequest extends Partial<CreateScheduleRequest> {
  clear_room_id?: boolean;
  clear_default_cwd?: boolean;
}

export interface ScheduledTask extends CreateScheduleRequest {
  id: string;
  enabled: boolean;
  room_mode: ScheduleRoomMode;
  next_run_at?: number | null;
  last_run_at?: number | null;
  last_run_status?: ScheduleRunStatus | null;
  last_room_id?: string | null;
  last_message_id?: string | null;
  last_error?: string | null;
  run_count: number;
  created_at: number;
  updated_at: number;
}

export interface ScheduleRunRecord {
  id: string;
  schedule_id: string;
  triggered_at: number;
  manual: boolean;
  status: ScheduleRunStatus;
  room_id?: string | null;
  message_id?: string | null;
  target_count: number;
  dispatched_count: number;
  delivery_ids: string[];
  error?: string | null;
}

export interface ScheduleDeletedPayload {
  id: string;
}

export type DeliveryStatus =
  | "queued"
  | "waiting_idle"
  | "debouncing"
  | "dispatched"
  | "remote_waiting"
  | "delivered"
  | "failed"
  | "cancelled";

export interface Attachment {
  name: string;
  mime_type?: string | null;
  uri?: string | null;
  text?: string | null;
}

export interface TokenUsage {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_tokens: number;
  estimated?: boolean;
}

export interface RoomTokenUsageSummary {
  room_id: string;
  message_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  total_tokens: number;
  estimated_count: number;
  by_peer: Record<string, TokenUsage>;
}

export interface RoomSummary {
  content: string;
  conclusion?: string | null;
  completed: string[];
  open_issues: string[];
  next_steps: string[];
  updated_by: string;
  updated_at: number;
  source_message_id?: string | null;
  rev: number;
  idempotency_key?: string | null;
}

export interface RoomSummaryWriteRequest {
  content: string;
  conclusion?: string | null;
  completed?: string[];
  open_issues?: string[];
  next_steps?: string[];
  source_message_id?: string | null;
  base_rev?: number;
  idempotency_key?: string | null;
}

export interface Room {
  id: string;
  title: string;
  archived?: boolean;
  created_at: number;
  updated_at: number;
  goal_id?: string | null;
  cloud_opt_in_peers?: string[];
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
  peer_sessions?: Record<string, string>;
  peer_models?: Record<string, string>;
  summary?: RoomSummary | null;
  /** Can outlive the summary itself after a clear. */
  summary_rev?: number;
  authority_hub_id?: string | null;
  authority_epoch?: number;
}

export interface RoomChannel {
  room_id: string;
  channel_id: string;
  canonical_key_json: string;
  display_label: string;
  created_by: string;
  created_at: number;
  message_count: number;
  last_at?: number | null;
}

export interface CreateRoomRequest {
  title?: string;
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
  create_worktree?: CreateWorktreeRequest;
  peer_models?: Record<string, string>;
}

export interface UpdateRoomRequest {
  title?: string;
  archived?: boolean;
  cloud_opt_in_peers?: string[];
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
  peer_models?: Record<string, string>;
}

export type WorktreeCowBackend = "apfs_clonefile" | "linux_reflink" | "windows_block_clone" | "fallback_copy";
export type WorktreeArtifactMode = "cow" | "symlink" | "shared" | "skip";

export interface WorktreeArtifactRecord {
  rel_path: string;
  mode: WorktreeArtifactMode;
  logical_bytes: number;
  physical_bytes: number;
}

export interface WorktreeDiskUsage {
  logical_bytes: number;
  physical_bytes: number;
  estimated_saved_bytes: number;
}

export interface WorktreeRecord {
  id: string;
  repo_root: string;
  name: string;
  path: string;
  branch: string;
  base_ref: string;
  cow_backend: WorktreeCowBackend;
  sparse_paths: string[];
  artifacts: WorktreeArtifactRecord[];
  room_id?: string;
  goal_id?: string;
  session_id?: string;
  ttl_secs?: number;
  created_at: number;
  last_used_at: number;
}

export interface WorktreeStatusView {
  record: WorktreeRecord;
  exists: boolean;
  dirty: boolean;
  current_branch?: string;
  head_oid?: string;
  is_merged: boolean;
  disk: WorktreeDiskUsage;
}

export interface CreateWorktreeRequest {
  peer_id?: string;
  repo_root: string;
  name: string;
  branch?: string;
  base_ref?: string;
  path?: string;
  sparse_paths?: string[];
  artifact_mode?: WorktreeArtifactMode;
  no_artifacts?: boolean;
  ttl_secs?: number;
  room_id?: string;
  goal_id?: string;
  session_id?: string;
}

export interface WorktreeMergeRequest {
  into_branch?: string;
  ff_only?: boolean;
}

export interface WorktreeMergeResult {
  id: string;
  merged: boolean;
  into_branch: string;
  head_oid: string;
  message: string;
}

export interface WorktreeGcRequest {
  repo_root?: string;
  dry_run?: boolean;
  ttl_secs?: number;
  merged_only?: boolean;
}

export interface WorktreeGcSkipped {
  id: string;
  path: string;
  reason: string;
}

export interface WorktreeGcResult {
  dry_run: boolean;
  removed: string[];
  skipped: WorktreeGcSkipped[];
  pruned_git_entries: boolean;
  freed_estimated_bytes: number;
}

export interface SessionFilter {
  workspace_path?: string;
  query?: string;
  run_state?: RunState;
  limit?: number;
  offset?: number;
}

export type MessagePurpose = "message" | "question" | "progress" | "handoff" | "answer" | "final" | "system";

export type RequestStatus = "pending_answer" | "pending_summary" | "delivered" | "partial_success"
  | "failed" | "unconfirmed" | "stopped";

export interface RequestProjection {
  request_id?: string | null;
  request_status?: RequestStatus | null;
  request_status_rev?: number | null;
  root_request_id?: string | null;
  root_request_status?: RequestStatus | null;
  root_request_status_rev?: number | null;
}

export interface ChatMessage extends RequestProjection {
  id: string;
  room_id: string;
  // Optional read projections. WS events and older histories may omit them.
  actor?: string | null;
  purpose?: MessagePurpose | null;
  targets?: string[] | null;
  expected_reply_to?: string | null;
  requires_action_for?: string[] | null;
  action_required?: boolean | null;
  claimed_now?: boolean | null;
  pending_for?: string[] | null;
  deliveries?: DeliveryRecord[];
  turn_id?: string | null;
  parent_turn_id?: string | null;
  round_id?: string | null;
  return_channel_id?: string | null;
  return_message_id?: string | null;
  return_peer?: string | null;
  return_session?: string | null;
  request_stopped?: boolean;
  channel_id?: string;
  source_message_id?: string | null;
  from_peer: string;
  from_session?: string | null;
  content: string;
  reply_to?: string | null;
  hop_count: number;
  attachments: Attachment[];
  created_at: number;
  token_usage?: TokenUsage | null;
}

// A missing flag is a legacy window, not proof that history is exhausted.
export type RoomMessagePage = ChatMessage[] & { readonly has_more?: boolean };

export interface MessageSearchHit {
  message: ChatMessage;
  snippet: string;
}

export interface DeliveryRecord extends RequestProjection {
  id: string;
  message_id: string;
  room_id: string;
  channel_id?: string;
  turn_id?: string | null;
  from_peer: string;
  target_peer: string;
  target_session?: string | null;
  session_strategy: SessionStrategy;
  status: DeliveryStatus;
  attempts: number;
  last_error?: string | null;
  debounce_until?: number | null;
  next_retry_at?: number | null;
  created_at: number;
  updated_at: number;
  delivered_at?: number | null;
  wait_reason?: string | null;
  remote_delivery_id?: string | null;
  remote_status?: DeliveryStatus | null;
  remote_wait_reason?: string | null;
  model?: string | null;
}

export interface HealthResponse {
  ok: boolean;
  version: string;
  pid: number;
  paused: boolean;
}

export interface SleepStatusPayload {
  sleeping: boolean;
  idle_sleep_minutes: number;
  last_activity_at: number;
  sleeping_since?: number | null;
  active_blockers: string[];
}

export interface StatusResponse {
  local_node_id?: string;
  paused: boolean;
  uptime_secs: number;
  peers_online: number;
  queued_deliveries: number;
  peers: PeerStatusSummary[];
  sleeping?: boolean;
  idle_sleep_minutes?: number;
  remote_waiting_deliveries?: number;
  stalled_sessions?: SessionRef[];
  blocked_deliveries?: DeliveryRecord[];
}

export interface SendMessageRequest {
  from_peer?: string;
  from_session?: string;
  room_id?: string;
  room_title?: string;
  channel_id?: string;
  channel_peers?: string[];
  targets: TargetRoute[];
  content: string;
  reply_to?: string;
  attachments?: Attachment[];
}

export interface SendMessageResponse extends RequestProjection {
  message_id: string;
  room_id: string;
  channel_id: string;
  turn_id?: string | null;
  supplement_request_id?: string | null;
  execution_started?: boolean;
  purpose?: MessagePurpose | null;
  deliveries: DeliveryRecord[];
  hints?: string[];
}

export type HumanReplyStrategy = "single" | "all" | "mention_only";

export interface HumanMessageRequest {
  op_id: string;
  content: string;
  channel_id?: string;
  channel_peers?: string[];
  routes?: TargetRoute[];
  preview_fingerprint?: string;
  supplement_request_id?: string;
  targets?: string[];
  reply_to?: string | null;
  reply_strategy?: HumanReplyStrategy;
  attachments?: Attachment[] | null;
}

export interface HumanMessagePreview {
  room_id: string;
  op_id: string;
  channel_id?: string | null;
  channel_peers?: string[];
  supplement_request_id?: string | null;
  workspaces?: Record<string, string | null>;
  targets: TargetRoute[];
  reply_strategy: HumanReplyStrategy;
  mentioned_peers: string[];
  quoted_peer: string | null;
  fingerprint: string;
}

export interface StopRequestResponse {
  request_id: string;
  stopped: true;
  deliveries: DeliveryRecord[];
  targets?: {
    delivery_id: string;
    target_peer: string;
    target_session?: string | null;
    status: DeliveryStatus;
    stop_status: "stopped" | "already_failed" | "already_received" | "unconfirmed";
  }[];
}

export type HarnessTarget =
  | "all"
  | "antigravity"
  | "dsh_desktop"
  | "chatgpt"
  | "claude"
  | "grok"
  | "codebuddy_cn"
  | "zcode"
  | "qoder"
  | "kimi"
  | "pi";

export interface HarnessDetection {
  id: string;
  name: string;
  installed: boolean;
  applied: boolean;
  running: boolean;
  running_gui?: boolean;
  running_cli?: boolean;
  supports_gui?: boolean;
  supports_cli?: boolean;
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
  goals?: GoalDetail[];
  schedules?: ScheduledTask[];
  sleeping?: boolean;
  idle_sleep_minutes?: number;
  remote_waiting_deliveries?: number;
  stalled_sessions?: SessionRef[];
  blocked_deliveries?: DeliveryRecord[];
}

export type StreamDeltaKind =
  | "text"
  | "thinking"
  | "tool_call"
  | "tool_result"
  | "status";

export type WorkStepKind = "thinking" | "tool_call" | "tool_result" | "text";

export interface WorkRecordStep {
  seq: number;
  time: number;
  kind: WorkStepKind;
  text?: string | null;
  call_id?: string | null;
  tool_name?: string | null;
  tool_input?: string | null;
  tool_output?: string | null;
  is_error?: boolean | null;
}

export interface MessageWorkRecordResponse {
  available: boolean;
  source?: string | null;
  session_id?: string | null;
  turn?: number | null;
  steps: WorkRecordStep[];
  note?: string | null;
}

export interface StreamDeltaPayload {
  peer_id: string;
  session_id: string;
  room_id?: string | null;
  channel_id?: string | null;
  message_id?: string | null;
  kind?: StreamDeltaKind;
  delta: string;
  call_id?: string | null;
  tool_name?: string | null;
  tool_input?: string | null;
  tool_output?: string | null;
  is_error?: boolean | null;
}

export interface LiveStreamState {
  key: string;
  peer_id: string;
  session_id: string;
  room_id: string;
  channel_id?: string | null;
  message_id?: string | null;
  text: string;
  steps: WorkRecordStep[];
  updated_at: number;
}

export interface ApprovalBlockedPayload {
  peer_id: string;
  session_id: string;
  room_id?: string | null;
  reason: string;
  request_id?: string | null;
}

export type RoomApprovalStatus = "pending" | "approved" | "denied" | "expired";
export type RoomApprovalSource = "mcp" | "codex_rpc" | "goal" | "adapter_blocked";
export type RoomApprovalKind = "command" | "file_change" | "permissions" | "elicitation" | "custom";
export type RoomApprovalDecision = "approve" | "deny";
export type RoomApprovalScope = "once" | "session";

export interface RoomApproval {
  id: string;
  room_id: string;
  peer_id: string;
  session_id?: string | null;
  source: RoomApprovalSource;
  kind: RoomApprovalKind;
  title: string;
  detail: string;
  payload_json?: string | null;
  status: RoomApprovalStatus;
  decision_note?: string | null;
  scope?: RoomApprovalScope | null;
  created_at: number;
  resolved_at?: number | null;
}

export interface ResolveRoomApprovalRequest {
  decision: RoomApprovalDecision;
  note?: string;
  scope?: RoomApprovalScope;
}

export interface UploadRoomAttachmentRequest {
  name: string;
  mime_type?: string;
  data_base64: string;
}

export interface UploadRoomAttachmentResponse extends Attachment {
  preview_url: string;
  size_bytes: number;
}

export interface SessionsBatchPayload {
  peer_id: string;
  sessions: SessionRef[];
}

export interface RoomDeletedPayload {
  id: string;
}

export interface PauseChangedPayload {
  paused: boolean;
}

export type GoalStatus =
  | "pending_approval"
  | "active"
  | "paused"
  | "needs_attention"
  | "completed"
  | "failed"
  | "cancelled";

export type GoalTaskStatus =
  | "pending"
  | "running"
  | "needs_input"
  | "needs_review"
  | "done"
  | "failed"
  | "cancelled";

export type GoalCallbackMode = "notify" | "inject";

export interface Goal {
  id: string;
  title: string;
  description: string;
  acceptance?: string | null;
  workspace_path: string;
  canonical_workspace: string;
  origin_peer: string;
  origin_session?: string | null;
  room_id: string;
  status: GoalStatus;
  callback_mode: GoalCallbackMode;
  lease_timeout_secs: number;
  parent_goal_id?: string | null;
  parent_task_id?: string | null;
  root_goal_id?: string | null;
  depth?: number;
  created_at: number;
  updated_at: number;
}

export interface GoalLoopConfig {
  enabled: boolean;
  max_rounds?: number;
  max_duration_secs?: number;
  max_stagnant_rounds?: number;
  max_handoff_chars?: number;
  fresh_session?: boolean;
  stop_file?: string | null;
  rotation?: { peer: string; role?: string; model?: string }[];
}

export interface GoalLoopState extends Required<GoalLoopConfig> {
  phase: "executing" | "settling" | "awaiting_worker" | "verifying" | "stopped";
  completed_rounds: number;
  extra_rounds: number;
  extra_seconds: number;
  deadline?: number | null;
  handoff?: string | null;
  trajectory: string[];
  stop_reason?: string | null;
  stagnant_cycles: number;
}

export interface GoalTask {
  loop?: GoalLoopState;
  id: string;
  goal_id: string;
  key: string;
  title: string;
  instruction: string;
  assignee_peer: string;
  workspace_path?: string | null;
  projection?: { projection_id: string; base_revision: string } | null;
  blocked_by: string[];
  lock_key?: string | null;
  blocked_by_lock_holder?: string | null;
  verify_cmd?: string | null;
  model?: string | null;
  status: GoalTaskStatus;
  completion_source?: string | null;
  approved_by?: string | null;
  summary?: string | null;
  question?: string | null;
  pending_answer?: string | null;
  verify_output?: string | null;
  worker_session_id?: string | null;
  dispatch_message_id?: string | null;
  delivery_id?: string | null;
  attempt: number;
  retry_count: number;
  started_at?: number | null;
  lease_expires_at?: number | null;
  created_at: number;
  updated_at: number;
}

export interface GoalEvent {
  id: string;
  goal_id: string;
  task_id?: string | null;
  kind: string;
  detail: string;
  created_at: number;
}

export interface GoalDetail {
  goal: Goal;
  tasks: GoalTask[];
  recent_events: GoalEvent[];
}

export interface GoalEventsPage {
  goal_id: string;
  events: GoalEvent[];
  total: number;
  limit: number;
  offset: number;
  has_more: boolean;
}

export interface GoalAttentionPayload {
  goal_id: string;
  goal_title: string;
  room_id: string;
  task_id?: string | null;
  task_title?: string | null;
  kind: string;
  message: string;
}

export interface GoalTaskInput {
  loop?: GoalLoopConfig;
  key: string;
  title: string;
  instruction: string;
  assignee_peer: string;
  workspace_path?: string | null;
  projection?: { projection_id: string; base_revision: string } | null;
  blocked_by?: string[];
  lock_key?: string | null;
  verify_cmd?: string | null;
  model?: string | null;
}

export interface CreateGoalRequest {
  /** Existing request to link when creating a Goal via the room endpoint. */
  request_id?: string;
  title: string;
  description: string;
  acceptance?: string;
  workspace_path: string;
  from_peer?: string;
  callback_mode?: GoalCallbackMode;
  tasks: GoalTaskInput[];
}

export interface GoalControlRequest {
  action: "approve" | "skip_verify" | "answer" | "retry" | "pause" | "resume" | "cancel";
  task_id?: string;
  text?: string;
  from_peer?: string;
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseUrl: string;
  publishedAt?: string | null;
  notes?: string | null;
  assetName?: string | null;
  assetSize?: number | null;
  downloadUrl?: string | null;
  sha256Url?: string | null;
  canInstallInApp: boolean;
}

export interface UpdateProgressPayload {
  stage: "downloading" | "verifying" | "installing" | "restarting" | string;
  downloadedBytes: number;
  totalBytes?: number | null;
  percent?: number | null;
  message: string;
}

export interface InstallUpdateResult {
  action: "restarting" | "opened_installer" | "launched_installer" | string;
  message: string;
}

export interface PostUpdateSyncResult {
  ran: boolean;
  previousVersion?: string | null;
  currentVersion: string;
  daemonRestarted: boolean;
  applyOk: boolean;
  applyChanged: boolean;
  applyError?: string | null;
  doctorOk: boolean;
  failedChecks: string[];
  irohUpdateTriggered?: boolean;
  irohUpdateTargetVersion?: string | null;
}

export interface CommandLogEntry {
  seq: number;
  id: string;
  timestamp_ms: number;
  command: string;
  argv: string[];
  command_line: string;
  cwd?: string | null;
  source: string;
  pid: number;
  exit_code: number;
  ok: boolean;
  duration_ms: number;
  output: string;
  error?: string | null;
}

export interface CommandLogsResponse {
  db_path: string;
  db_bytes: number;
  total_count: number;
  filtered_count?: number;
  has_more?: boolean;
  retention_days: number;
  max_cli_entries: number;
  max_hook_entries: number;
  entries: CommandLogEntry[];
}

export interface DaemonLogsResponse {
  log_path: string;
  lines: string[];
  total_lines: number;
  matched_lines?: number;
  truncated?: boolean;
}

export type WsUiEvent =
  | { type: "snapshot"; payload: UiSnapshotPayload }
  | { type: "peer_updated"; payload: PeerStatusSummary }
  | { type: "session_updated"; payload: SessionRef }
  | { type: "sessions_batch"; payload: SessionsBatchPayload }
  | { type: "message_created"; payload: ChatMessage }
  | { type: "message_updated"; payload: ChatMessage }
  | { type: "room_updated"; payload: Room }
  | { type: "room_deleted"; payload: RoomDeletedPayload }
  | { type: "delivery_updated"; payload: DeliveryRecord }
  | { type: "stream_delta"; payload: StreamDeltaPayload }
  | { type: "approval_blocked"; payload: ApprovalBlockedPayload }
  | { type: "approval_requested"; payload: RoomApproval }
  | { type: "approval_resolved"; payload: RoomApproval }
  | { type: "pause_changed"; payload: PauseChangedPayload }
  | { type: "sleep_changed"; payload: SleepStatusPayload }
  | { type: "session_graph_progress"; payload: SessionGraphProgressPayload }
  | { type: "goal_updated"; payload: GoalDetail }
  | { type: "goal_attention"; payload: GoalAttentionPayload }
  | { type: "goal_deleted"; payload: { id: string } }
  | { type: "schedule_updated"; payload: ScheduledTask }
  | { type: "schedule_deleted"; payload: ScheduleDeletedPayload }
  | { type: "schedule_run_recorded"; payload: ScheduleRunRecord }
  | { type: "command_logged"; payload: CommandLogEntry }
  | { type: "command_logs_cleared" }
  | { type: "federation_updated" }
  | { type: "federation_pair_requested"; payload: FederationPairRequest }
  | { type: "federation_lan_updated"; payload: DiscoveredLanNode[] };

export type SessionGraphSource =
  | "dsh"
  | "antigravity"
  | "chatgpt"
  | "claude"
  | "grok"
  | "codebuddy"
  | "zcode"
  | "qoder"
  | "kimi"
  | "pi"
  | "flock_rooms";

export type SessionGraphOperation =
  | "recall"
  | "search"
  | "session"
  | "event"
  | "trace"
  | "timeline"
  | "workspaces"
  | "status"
  | "touched"
  | "index";

export interface SessionGraphQueryRequest {
  operation?: SessionGraphOperation;
  mode?: "cards" | string;
  query?: string;
  session_id?: string;
  seq?: number;
  around_seq?: number;
  start_seq?: number;
  end_seq?: number;
  before_seq?: number;
  window_turns?: number;
  fold_tools?: boolean;
  max_chars?: number;
  limit?: number;
  offset?: number;
  window_before?: number;
  window_after?: number;
  depth?: number;
  workspace?: string;
  source?: string;
  since?: number;
  until?: number;
  kinds?: string[];
  has_errors?: boolean;
  file?: string;
  dedupe_by_session?: boolean;
  max_snippet_chars?: number;
  force?: boolean;
  node?: string;
}

export interface SessionGraphHit {
  score_breakdown?: MemoryScoreBreakdown;
  sessionId: string;
  source: string;
  title?: string;
  workspace: string;
  time: number;
  kind: string;
  seq: number;
  turn?: number;
  snippet: string;
  length: number;
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
}

export interface SessionGraphUnavailableNode {
  hubId: string;
  displayName: string;
  reason: string;
}

export interface SessionGraphPageInfo {
  hasMore?: boolean;
  nextOffset?: number | null;
  candidateCapped?: boolean;
  snippetsClipped?: boolean;
}

export interface SessionGraphWarnings {
  unavailableNodes?: SessionGraphUnavailableNode[];
  remoteErrors?: SessionGraphRemoteError[];
  degraded?: boolean;
  degradedReason?: string;
  degraded_reason?: string;
}

export interface SessionGraphVectorInfo {
  vectorUsed?: boolean;
  vectorCount?: number;
  vectorStatus?: string;
  vector_used?: boolean;
  vector_count?: number;
  vector_status?: string;
}

export interface SessionGraphSearchResponse extends SessionGraphWarnings, SessionGraphPageInfo {
  retrieval?: MemoryRetrieval;
  operation: "search";
  hits: SessionGraphHit[];
  total: number;
  truncated: boolean;
}

export interface SessionGraphRecallMatchSignals {
  bm25Rank: number | null;
  vecScore: number | null;
  exactAnd?: boolean;
  termCoverage?: number;
}

export interface SessionGraphRecallCard {
  score_breakdown?: MemoryScoreBreakdown;
  source: string;
  sessionId: string;
  workspace: string;
  title?: string;
  chunkIdx: number;
  startSeq: number;
  endSeq: number;
  startTurn?: number;
  endTurn?: number;
  time: number;
  digest: string;
  files: string[];
  score: number;
  matchSignals: SessionGraphRecallMatchSignals;
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
}

export interface SessionGraphRemoteError {
  hubId: string;
  displayName: string;
  error: string;
  code?: string;
  status?: number;
  retryable?: boolean;
}

export interface SessionGraphRecallResponse extends SessionGraphWarnings, SessionGraphPageInfo, SessionGraphVectorInfo {
  retrieval?: MemoryRetrieval;
  operation: "recall";
  cards: SessionGraphRecallCard[];
  total: number;
  truncated: boolean;
  totalChars: number;
  estimatedTokens: number;
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
}

export interface SessionGraphToolSummary {
  toolName: string | null;
  path: string | null;
  status: string | null;
  exitCode: number | null;
  errorHint: string | null;
}

export interface SessionGraphSessionEntry {
  seq: number;
  time: number;
  kind: string;
  turn?: number;
  text: string;
  clipped: boolean;
  folded?: boolean;
  eventSeq?: number;
  originalChars?: number;
  toolSummary?: SessionGraphToolSummary;
}

export interface SessionGraphSessionWindow {
  aroundSeq: number | null;
  startSeq: number | null;
  endSeq: number | null;
  boundedEndSeq?: number | null;
  windowTurns: number | null;
  foldTools: boolean;
}

export interface SessionGraphSessionResponse extends SessionGraphWarnings {
  operation: "session";
  session: SessionGraphTimelineSession;
  entries: SessionGraphSessionEntry[];
  children: string[];
  budgetChars: number;
  usedChars: number;
  truncated: boolean;
  nextSeq: number | null;
  prevSeq?: number | null;
  window: SessionGraphSessionWindow;
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
  inspectorContinuationError?: string;
}

export interface SessionGraphRawEventSummary {
  seq: number;
  time: number;
  type: string;
}

export interface SessionGraphRawEvent {
  seq: number;
  time: number;
  type: string;
  data?: unknown;
  record?: unknown;
}

export interface SessionGraphEventResponse {
  operation: "event";
  session: SessionGraphTimelineSession;
  event: SessionGraphRawEvent;
  before: SessionGraphRawEventSummary[];
  after: SessionGraphRawEventSummary[];
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
}

export interface SessionGraphSourceStat {
  source: string;
  sessions: number;
  entries: number;
  digests: number;
}

export interface SessionGraphStatusResponse extends SessionGraphWarnings {
  operation: "status";
  indexed: boolean;
  needsRebuild?: boolean;
  indexPath: string;
  schemaVersion?: number;
  sessions: number;
  liveSessions: number;
  entries: number;
  digests?: number;
  workspaces: number;
  indexedAt?: number;
  bytes: number;
  bySource?: SessionGraphSourceStat[];
}

export interface SessionGraphTouchedFile {
  path: string;
  count: number;
  lastAt: number;
  sessionIds: string[];
  tools: string[];
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
}

export interface SessionGraphTouchedResponse extends SessionGraphWarnings, SessionGraphPageInfo {
  operation: "touched";
  files: SessionGraphTouchedFile[];
  total: number;
  truncated: boolean;
}

export interface SessionGraphTraceNode {
  session: SessionGraphTimelineSession;
  descendants: SessionGraphTraceNode[];
}

export interface SessionGraphTraceResponse {
  operation: "trace";
  kind: "session" | "event";
  target?: SessionGraphTimelineSession;
  ancestors?: SessionGraphTimelineSession[];
  descendants?: SessionGraphTraceNode[];
  complete?: boolean;
}

export interface SessionGraphIndexResponse {
  retrieval?: MemoryRetrieval;
  indexPath: string;
  added: number;
  updated: number;
  skipped: number;
  removed: number;
  discovered: number;
  failed: Array<{ path: string; reason: string }>;
  entries: number;
  sessions: number;
  workspaces: number;
  bytes: number;
  elapsedMs: number;
}

export interface SessionGraphTimelineSession {
  nodeId?: string;
  nodeName?: string;
  peerPrefix?: string;
  sessionId: string;
  source: string;
  title?: string;
  workspace: string;
  createdAt: number;
  lastAt: number;
  turns: number;
  entries: number;
  parentSession?: string;
  origin?: string;
  agentPreset?: string;
}

export interface SessionGraphTimelineResponse extends SessionGraphWarnings, SessionGraphPageInfo {
  operation: "timeline";
  sessions: SessionGraphTimelineSession[];
  truncated: boolean;
}

export interface SessionGraphWorkspaceStat {
  workspace: string;
  sessions: number;
  entries: number;
  firstAt: number;
  lastAt: number;
}

export interface SessionGraphWorkspacesResponse extends SessionGraphWarnings {
  operation: "workspaces";
  workspaces: SessionGraphWorkspaceStat[];
  total: number;
}

export interface SessionGraphSourceDiscovery {
  source: string;
  display_name: string;
  root_path: string;
  available: boolean;
  session_count: number;
  total_bytes: number;
  workspaces_sample: string[];
}

export interface SessionGraphSourceProgress {
  source: string;
  discovered: number;
  processed: number;
  entries: number;
  status: "pending" | "scanning" | "parsing" | "done" | string;
}

export interface SessionGraphProgressPayload {
  run_id: string;
  phase: string;
  phase_progress?: number;
  current_source?: string | null;
  current_workspace?: string | null;
  current_session_id?: string | null;
  total_sessions: number;
  processed_sessions: number;
  entries_indexed: number;
  elapsed_ms: number;
  per_source: SessionGraphSourceProgress[];
  recent_items: string[];
  report?: SessionGraphIndexResponse | null;
  error?: string | null;
}

export interface SessionGraphSetupResponse {
  initialized: boolean;
  enabled_sources: string[];
  updated_at: number;
  syncing: boolean;
  progress?: SessionGraphProgressPayload | null;
}

export interface SessionGraphSyncRequest {
  sources: string[];
  force?: boolean;
  save_setup?: boolean;
}

export const ASSET_PEERS = [
  "antigravity",
  "dsh",
  "chatgpt",
  "claude",
  "grok",
  "codebuddy_cn",
  "zcode",
  "qoder",
  "kimi",
  "pi",
] as const;

export type AssetPeerId = (typeof ASSET_PEERS)[number];

export type McpTransport =
  | {
      type: "stdio";
      command: string;
      args: string[];
      env: Record<string, string>;
      cwd?: string | null;
    }
  | {
      type: "http" | "sse";
      url: string;
      headers: Record<string, string>;
    };

export interface ManagedMcpServer {
  id: string;
  scope: "global";
  description?: string | null;
  transport: McpTransport;
  enabled_peers: string[];
  keep_alive: boolean;
  idle_timeout_secs: number;
  call_timeout_secs: number;
  created_at: number;
  updated_at: number;
}

export interface McpServerView {
  server: ManagedMcpServer;
  tool_count: number;
  tools_updated_at?: number | null;
  runtime_status: string;
  last_used_at?: number | null;
  last_error?: string | null;
  stashed_harnesses: string[];
}

export interface DiscoveredMcpInstance {
  harness: string;
  config_path: string;
  transport: McpTransport;
  takeover_supported: boolean;
  locked: boolean;
  lock_reason?: string | null;
  raw_summary: string;
}

export interface DiscoveredMcpGroup {
  id: string;
  instances: DiscoveredMcpInstance[];
  has_conflict: boolean;
  diff_summary: string[];
  locked: boolean;
  lock_reason?: string | null;
}

export interface McpOverviewResponse {
  managed: McpServerView[];
  discovered: DiscoveredMcpGroup[];
}

export interface UpsertMcpServerRequest {
  id: string;
  description?: string | null;
  transport: McpTransport;
  enabled_peers: string[];
  keep_alive: boolean;
  idle_timeout_secs?: number;
  call_timeout_secs?: number;
}

export interface CachedMcpTool {
  name: string;
  description?: string | null;
  input_schema: unknown;
}

export interface McpRefreshResponse {
  server: string;
  tools: CachedMcpTool[];
}

export interface McpDisconnectResponse {
  server: string;
  disconnected: boolean;
}

export interface AssetActionPreview {
  action: string;
  harness: string;
  path: string;
  summary: string;
  diff_preview: string;
}

export interface AssetMutationResult {
  dry_run: boolean;
  actions: AssetActionPreview[];
  message: string;
}

export interface AdoptMcpRequest {
  server_id: string;
  source_harness: string;
  enabled_peers: string[];
  take_over_harnesses: string[];
  dry_run: boolean;
}

export interface RollbackMcpRequest {
  server_id?: string | null;
  harness?: string | null;
  dry_run: boolean;
}

export interface McpToolsListRequest {
  server?: string;
  query?: string;
}

export interface McpListedServer {
  server: string;
  transport: string;
  status: string;
  tool_count: number;
  cached: boolean;
}

export interface McpListedTool {
  server: string;
  tool: string;
  description?: string | null;
}

export interface McpToolsListResponse {
  caller_peer?: string | null;
  servers: McpListedServer[];
  tools: McpListedTool[];
}

export interface McpToolsSchemaRequest {
  server: string;
  tool: string;
}

export interface McpToolsSchemaResponse {
  server: string;
  tool: string;
  description?: string | null;
  inputSchema: unknown;
}

export interface ManagedSkill {
  id: string;
  scope: "global";
  name: string;
  description: string;
  enabled_peers: string[];
  file_count: number;
  source_origin?: string | null;
  stashed_harnesses: string[];
  updated_at: number;
}

export interface DiscoveredSkillInstance {
  harness: string;
  path: string;
  is_symlink: boolean;
  symlink_target?: string | null;
  takeover_supported: boolean;
  description: string;
  file_count: number;
  content_hash: string;
  locked: boolean;
  lock_reason?: string | null;
}

export interface DiscoveredSkillGroup {
  id: string;
  instances: DiscoveredSkillInstance[];
  has_conflict: boolean;
  diff_summary: string[];
  locked: boolean;
  lock_reason?: string | null;
}

export interface SkillsOverviewResponse {
  managed: ManagedSkill[];
  discovered: DiscoveredSkillGroup[];
}

export interface SkillContentResponse {
  id: string;
  content: string;
}

export interface UpsertSkillRequest {
  id: string;
  content: string;
  enabled_peers: string[];
}

export interface ImportSkillRequest {
  source_path: string;
  id?: string | null;
  enabled_peers: string[];
}

export interface AdoptSkillRequest {
  skill_id: string;
  source_harness: string;
  enabled_peers: string[];
  take_over_harnesses: string[];
  dry_run: boolean;
}

export interface RollbackSkillRequest {
  skill_id?: string | null;
  harness?: string | null;
  dry_run: boolean;
}

export interface ExternalSourceInfo {
  id: string;
  label: string;
  kind: "mcp" | "skill" | string;
  path: string;
  custom: boolean;
  exists: boolean;
}

export interface AddAssetSourceRequest {
  kind: "mcp" | "skill";
  label: string;
  path: string;
}

export type FederationListenMode = "loopback_only" | "lan_all_interfaces";
export type IrohRelayMode = "default" | "custom" | "disabled";

export interface FederationInboundTokenSummary {
  id: string;
  label: string;
  token_preview: string;
  created_at: number;
  remote_node_id?: string | null;
  scopes: string[];
}

export interface FederationConfigView {
  node_id: string;
  display_name: string;
  enabled: boolean;
  listen_mode: FederationListenMode;
  discoverable: boolean;
  allow_lan_pairing: boolean;
  external_url?: string | null;
  allowed_hosts: string[];
  allow_any_tunnel_host: boolean;
  allow_remote_verify_cmd: boolean;
  iroh_enabled?: boolean;
  iroh_relay_mode?: IrohRelayMode;
  iroh_custom_relay_url?: string | null;
  relay_url?: string | null;
  allow_query_token_grace?: boolean;
  allow_unbound_node_identity?: boolean;
  workspace_projection_enabled?: boolean;
  projection_max_file_bytes?: number;
  projection_max_bytes?: number;
  projection_max_total_bytes?: number;
  projection_max_file_count?: number;
  projection_sandbox_ttl_secs?: number;
  projection_auto_apply?: boolean;
  inbound_tokens: FederationInboundTokenSummary[];
}

export interface UpdateFederationConfigRequest {
  display_name?: string;
  enabled?: boolean;
  listen_mode?: FederationListenMode;
  discoverable?: boolean;
  allow_lan_pairing?: boolean;
  external_url?: string | null;
  allowed_hosts?: string[];
  allow_any_tunnel_host?: boolean;
  allow_remote_verify_cmd?: boolean;
  iroh_enabled?: boolean;
  iroh_relay_mode?: IrohRelayMode;
  iroh_custom_relay_url?: string | null;
  relay_url?: string | null;
  allow_query_token_grace?: boolean;
  allow_unbound_node_identity?: boolean;
  workspace_projection_enabled?: boolean;
  projection_max_file_bytes?: number;
  projection_max_bytes?: number;
  projection_max_total_bytes?: number;
  projection_max_file_count?: number;
  projection_sandbox_ttl_secs?: number;
  projection_auto_apply?: boolean;
}

export interface CreateFederationTokenRequest {
  label: string;
  remote_node_id?: string;
  scopes?: string[];
  preset?: "full" | "cloud_peer";
}

export interface CreateFederationTokenResponse {
  summary: FederationInboundTokenSummary;
  token: string;
}

export interface RemotePeerDescriptor {
  id: string;
  display_name: string;
  aliases: string[];
  harness_kind: HarnessKind;
  capabilities: string[];
  description: string;
  online: boolean;
  inbound_mode: InboundMode;
  can_be_called: boolean;
  active_sessions: number;
}

export type RemoteHubMode = "paired" | "manual";

export interface RemoteHubSummary {
  id: string;
  remote_node_id?: string | null;
  display_name: string;
  os?: string | null;
  url: string;
  fallback_urls: string[];
  has_token: boolean;
  token_preview: string;
  peer_prefix: string;
  mode: RemoteHubMode;
  enabled: boolean;
  auto_sync_peers: boolean;
  exposed_remote_peers?: string[] | null;
  online: boolean;
  connected_url?: string | null;
  transport_kind?: string | null;
  latency_ms?: number | null;
  remote_peers: RemotePeerDescriptor[];
  last_seen_at?: number | null;
  last_error?: string | null;
  created_at: number;
  updated_at: number;
}

export interface CreateRemoteHubRequest {
  display_name: string;
  url: string;
  fallback_urls?: string[];
  auth_token: string;
  peer_prefix?: string;
  enabled?: boolean;
  auto_sync_peers?: boolean;
  exposed_remote_peers?: string[];
}

export interface UpdateRemoteHubRequest {
  display_name?: string;
  url?: string;
  fallback_urls?: string[];
  auth_token?: string;
  peer_prefix?: string;
  enabled?: boolean;
  auto_sync_peers?: boolean;
  exposed_remote_peers?: string[] | null;
}

export interface DiscoveredLanNode {
  node_id: string;
  display_name: string;
  os: string;
  version: string;
  ip: string;
  port: number;
  url: string;
  peer_count: number;
  allow_pairing: boolean;
  last_seen_at: number;
  already_paired: boolean;
}

export type PairRequestStatus = "pending" | "approved" | "rejected" | "expired";

export interface FederationPairRequest {
  request_id: string;
  from_node_id: string;
  from_name: string;
  from_os: string;
  from_url: string;
  from_ip: string;
  verification_code: string;
  status: PairRequestStatus;
  created_at: number;
  expires_at: number;
}

export interface OutboundPairTracker {
  request_id: string;
  target_url: string;
  target_node_id: string;
  target_name: string;
  target_os: string;
  verification_code: string;
  status: PairRequestStatus;
  created_at: number;
  expires_at: number;
  error?: string | null;
}

export interface PairRequestsResponse {
  incoming: FederationPairRequest[];
  outgoing: OutboundPairTracker[];
}

export interface FederationStatusResponse {
  config: FederationConfigView;
  bind_addr: string;
  lan_urls: string[];
  discovery_port: number;
  hubs: RemoteHubSummary[];
  discovered_lan_nodes: DiscoveredLanNode[];
  pending_pair_requests: FederationPairRequest[];
  bind_error?: string | null;
  iroh_endpoint_id?: string | null;
  iroh_url?: string | null;
  iroh_home_relay?: string | null;
  iroh_online?: boolean;
  iroh_error?: string | null;
  iroh_module_installed?: boolean;
  iroh_module_path?: string | null;
  iroh_module_version?: string | null;
  iroh_module_downloading?: boolean;
  iroh_module_download_progress?: number | null;
  iroh_module_download_error?: string | null;
  iroh_module_update_available?: boolean;
  iroh_module_latest_version?: string | null;
}

export interface IrohModuleActionResponse {
  installed: boolean;
  downloading: boolean;
  path?: string | null;
  version?: string | null;
  message: string;
}

export interface FederationNodeInfo {
  node_id: string;
  display_name: string;
  os: string;
  version: string;
  listen_mode: FederationListenMode;
  allow_lan_pairing: boolean;
  external_url?: string | null;
  lan_urls: string[];
  iroh_endpoint_id?: string | null;
  iroh_url?: string | null;
  iroh_home_relay?: string | null;
  peer_count: number;
}

export interface FederationInviteSummary {
  invite_id: string;
  label: string;
  url: string;
  fallback_urls: string[];
  created_at: number;
  expires_at: number;
  consumed: boolean;
}

export interface CreateFederationInviteResponse {
  summary: FederationInviteSummary;
  invite_code: string;
}

export interface RedeemFederationInviteResult {
  hub: RemoteHubSummary;
  synced_peers: number;
  bidirectional: boolean;
}

export interface FederationTestResult {
  ok: boolean;
  connected_url?: string | null;
  transport_kind?: string | null;
  latency_ms?: number | null;
  node_info?: FederationNodeInfo | null;
  remote_peers: RemotePeerDescriptor[];
  error?: string | null;
}

export type ProjectionRole = "origin" | "worker";
export type ProjectionStatus =
  | "preparing"
  | "syncing"
  | "ready"
  | "running"
  | "diff_pending"
  | "applied"
  | "conflict"
  | "expired"
  | "cancelled"
  | "failed";

export interface ProjectionStorageItem {
  projection_id: string;
  role: ProjectionRole;
  peer_hub_id?: string | null;
  origin_node_id: string;
  origin_workspace?: string | null;
  local_path?: string | null;
  path_exists: boolean;
  file_count: number;
  size_bytes: number;
  status: ProjectionStatus;
  base_revision?: string | null;
  head_revision?: string | null;
  candidate_revision?: string | null;
  has_conflicts: boolean;
  last_backup_dir?: string | null;
  last_error?: string | null;
  updated_at: number;
  expires_at?: number | null;
  origin_acked_at?: number | null;
}

export interface ProjectionStorageSummary {
  root_path: string;
  blob_cache_path: string;
  blob_cache_bytes: number;
  total_sandbox_bytes: number;
  total_bytes: number;
  quota_total_bytes: number;
  items: ProjectionStorageItem[];
}

export interface ProjectionFileDiff {
  path: string;
  change: "added" | "modified" | "deleted" | string;
  unified_diff?: string | null;
  eol_only: boolean;
}

export interface ProjectionApplyConflict {
  path: string;
  reason: string;
  base_hash?: string | null;
  local_hash?: string | null;
  remote_hash?: string | null;
}

export interface ProjectionApplyResult {
  projection_id: string;
  revision: string;
  applied: boolean;
  written_files: number;
  deleted_files: number;
  backup_dir?: string | null;
  conflicts: ProjectionApplyConflict[];
  diffs: ProjectionFileDiff[];
}

export interface ProjectionGcResult {
  deleted_sandboxes: string[];
  removed_blobs: number;
  reclaimed_bytes: number;
}

export type MemoryVaultScope = "global" | "workspace" | "agent" | "shared";
export type MemoryVaultKind = "user" | "feedback" | "project" | "reference";

export type WorkspaceReviewRequest = { workspace: string } & (
  { action: "preview" } | { action: "archive"; id: string } | { action: "restore"; revision: string }
);

export interface WorkspaceRevision {
  id: string;
  etag: string;
  updated_at?: number;
  workspace: string;
  scope: "workspace";
  draft: false;
  type: MemoryVaultKind;
  title: string;
  content: string;
}

export interface RefinerAdvice<T> {
  advisory_only: true;
  source: "local_model" | "flock_agent" | "deterministic";
  fallback_reason: string | null;
  value: T;
}

export interface WorkspaceReviewReport {
  refiner?: RefinerAdvice<{ explanation: string; recommendation: string; keep_ids: string[] }>;
  etag: string;
  conflicts: WorkspaceRevision[][];
  archived: WorkspaceRevision[];
  warnings: string[];
}

export type LearningRequest = {
  source_workspace: string;
  workspace: string;
  max_tokens?: number;
} & ({ action: "preview" } | { action: "approve" | "dismiss"; id: string }
  | { action: "replace"; id: string; replace_ids: string[] });

export interface RelatedRule extends WorkspaceRevision {
  stale: boolean;
  source_refs: string[];
}

export interface LearningReport {
  refiner?: RefinerAdvice<{
    candidates: { type: MemoryVaultKind; content: string; topic?: string; rationale?: string }[];
  }>;
  etag: string;
  scanned: number;
  truncated: boolean;
  published: string | null;
  replaced?: string[];
  related?: Record<string, RelatedRule[]>;
  warnings: string[];
  candidates: {
    id: string;
    topic?: string;
    type: "feedback" | "project" | "user";
    startup: "full" | "partial" | "omitted";
    adaptive_startup?: "full" | "partial" | "omitted";
    content: string;
    evidence: { source: string; session_id: string; seq: number }[];
  }[];
}

// Hubs serialize the note kind as either "type" or "kind". Older notes can
// identify themselves by path or slug and store the Markdown in "body".
export interface MemoryVaultNote {
  score_breakdown?: MemoryScoreBreakdown;
  id?: string;
  key?: string;
  slug?: string;
  path?: string;
  scope: MemoryVaultScope;
  type?: MemoryVaultKind;
  kind?: MemoryVaultKind;
  title?: string;
  content?: string;
  body?: string;
  summary?: string;
  workspace?: string | null;
  agent?: string | null;
  tags?: string[];
  draft?: boolean;
  updated_at?: number | string;
  created_at?: number | string;
  staleness_days?: number;
  stale?: boolean;
  etag?: string;
}

export type MemoryVaultNoteInput = {
  id?: string;
  scope: MemoryVaultScope;
  title?: string;
  workspace?: string | null;
  agent?: string | null;
  tags?: string[];
  draft?: boolean;
  isDraft?: boolean;
  is_draft?: boolean;
  staleness_days?: number;
  stalenessDays?: number;
} & ({ type: MemoryVaultKind; kind?: never } | { kind: MemoryVaultKind; type?: never })
  & ({ content: string; body?: never } | { body: string; content?: never });

export type MemoryVaultSaveRequest = MemoryVaultNoteInput;

export interface MemoryVaultMemoryMdBudget {
  indexLines: number;
  indexBytes: number;
}

export type MemoryVaultWarning = string;

export interface MemoryVaultSnapshot extends MemoryVaultMemoryMdBudget {
  retrieval?: MemoryRetrieval;
  notes: MemoryVaultNote[];
  total: number;
  etag: string;
  staleness_days: number;
  stale: boolean;
  memory_md: string;
  warnings: MemoryVaultWarning[];
}

export interface MemoryVaultSaveResponse extends MemoryVaultMemoryMdBudget {
  note: MemoryVaultNote;
  etag: string;
  memory_md: string;
  warnings: MemoryVaultWarning[];
}

// The original Hub upsert endpoint returns the saved note directly.
export type MemoryVaultUpsertResponse = MemoryVaultNote | MemoryVaultSaveResponse;

export interface MemoryVaultListQuery {
  id?: string;
  scope?: MemoryVaultScope | "all";
  q?: string;
  type?: MemoryVaultKind;
  kind?: MemoryVaultKind;
  workspace?: string;
  agent?: string;
  query?: string;
  stale_only?: boolean;
  staleness_days?: number;
  limit?: number;
}

export interface MemoryVaultSearchQuery {
  query: string;
  workspace?: string;
  agent?: string;
  history?: boolean;
  limit?: number;
}

// Search returns references, never the Markdown body or the version required for editing.
export type MemoryVaultSearchHit = Pick<MemoryVaultNote,
  "scope" | "workspace" | "agent" | "type" | "title" | "updated_at" | "stale" | "score_breakdown"
> & { id: string };

export interface MemoryVaultSearchResponse {
  kind: "vault";
  notes: MemoryVaultSearchHit[];
  total?: number;
  truncated: boolean;
  retrieval: MemoryRetrieval;
  history?: {
    cards: SessionGraphRecallCard[];
    total?: number;
    truncated?: boolean;
    retrieval?: "hybrid" | "default";
    degraded?: boolean;
    reason?: string;
  };
}

export interface MemoryVaultConsolidateRequest {
  scope?: MemoryVaultScope;
  kind?: MemoryVaultKind;
  dry_run?: boolean;
}

// Older Hubs only support whole-vault consolidation and optional stale draft pruning.
export interface MemoryVaultHubConsolidateRequest {
  dry_run?: boolean;
  prune_stale?: boolean;
}

export interface MemoryVaultConsolidateResponse {
  refiner?: RefinerAdvice<{ groups: { title: string; summary: string; note_ids: string[] }[] }>;
  etag?: string;
  snapshot_etag?: string;
  summary?: string;
  indexLines?: number;
  indexBytes?: number;
  dry_run: boolean;
  scanned: number;
  duplicates: number;
  merged: number;
  removed: number;
  stale_removed: number;
  index_lines?: number;
  index_bytes?: number;
  warnings: MemoryVaultWarning[];
}

export type MemoryVaultMaintenanceAction = "quick_check" | "vacuum" | "prune";

export interface MemoryVaultMaintenanceRequest {
  action: MemoryVaultMaintenanceAction;
  dry_run?: boolean;
  days?: number;
  max_mb?: number;
}

export interface MemoryVaultMaintenanceResponse {
  ok: boolean;
  status: string;
  details: string;
  warnings: MemoryVaultWarning[];
  action: MemoryVaultMaintenanceAction;
  dry_run: boolean;
  days: number | null;
  max_mb: number | null;
}

export interface MemoryVaultContextQuery {
  adaptive?: boolean;
  workspace?: string;
  agent?: string;
  query?: string;
  limit?: number;
  max_tokens?: number;
}

export interface MemoryVaultContextResponse {
  context: string;
  note_ids: string[];
  tokens: number;
  truncated: boolean;
}

export interface MemoryVaultDeleteResponse {
  deleted: boolean;
  id: string;
  etag?: string;
}

export type MemoryMaintenanceRequest = MemoryVaultMaintenanceRequest;
export type MemoryMaintenanceResponse = MemoryVaultMaintenanceResponse;
export type MemoryContextParams = MemoryVaultContextQuery;
export type MemoryContextResponse = MemoryVaultContextResponse;

export type WebhookEventKind =
  | "room.message.created"
  | "goal.status.changed"
  | "goal.attention_required"
  | "peer.status.changed"
  | "delivery.failed";

export interface WebhookRetryPolicy {
  max_retries: number;
  initial_backoff_ms: number;
  timeout_ms: number;
}

export interface OutboundWebhookView {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
  events: WebhookEventKind[];
  has_signing_secret: boolean;
  headers: Record<string, string>;
  retry_policy: WebhookRetryPolicy;
  created_at: number;
  updated_at: number;
}

export type WebhookDeliveryStatus = "pending" | "delivered" | "failed";

export interface WebhookDeliveryLog {
  id: string;
  webhook_id: string;
  event: string;
  status: WebhookDeliveryStatus;
  http_status?: number | null;
  duration_ms: number;
  attempts: number;
  error_summary?: string | null;
  created_at: number;
}

export type InboundWebhookAction = "send_message" | "create_goal";

export interface InboundWebhookView {
  id: string;
  name: string;
  enabled: boolean;
  token_prefix: string;
  has_signing_secret: boolean;
  action: InboundWebhookAction;
  default_peer_id?: string | null;
  default_room_id?: string | null;
  default_cwd?: string | null;
  default_session_strategy?: SessionStrategy | null;
  default_model?: string | null;
  allow_model_override: boolean;
  endpoint_path: string;
  created_at: number;
  updated_at: number;
  last_triggered_at?: number | null;
}

export interface InboundWebhookSecretResponse {
  webhook: InboundWebhookView;
  token: string;
}

export interface CreateOutboundWebhookRequest {
  name: string;
  url: string;
  enabled?: boolean;
  events?: WebhookEventKind[];
  signing_secret?: string;
  headers?: Record<string, string>;
  retry_policy?: WebhookRetryPolicy;
}

export interface UpdateOutboundWebhookRequest {
  name?: string;
  url?: string;
  enabled?: boolean;
  events?: WebhookEventKind[];
  signing_secret?: string;
  headers?: Record<string, string>;
  retry_policy?: WebhookRetryPolicy;
}

export interface CreateInboundWebhookRequest {
  name: string;
  enabled?: boolean;
  signing_secret?: string;
  action?: InboundWebhookAction;
  default_peer_id?: string;
  default_room_id?: string;
  default_cwd?: string;
  default_session_strategy?: SessionStrategy;
  default_model?: string;
  allow_model_override?: boolean;
}

export interface UpdateInboundWebhookRequest {
  name?: string;
  enabled?: boolean;
  signing_secret?: string;
  action?: InboundWebhookAction;
  default_peer_id?: string;
  default_room_id?: string;
  default_cwd?: string;
  default_session_strategy?: SessionStrategy;
  default_model?: string;
  allow_model_override?: boolean;
}

export interface WebhookTestResponse {
  delivery: WebhookDeliveryLog;
}

export type ModuleId = "worktree" | "memory" | "iroh";

export type ModuleInstallSource = "npm" | "release" | "path" | "custom";

export interface ModuleDescriptor {
  id: ModuleId;
  display_name: string;
  description: string;
  npm_package: string;
  binary_name: string;
  cli_aliases: string[];
  standalone_capable: boolean;
  dependencies: string[];
  mcp_tools: string[];
}

export interface ModuleStatusSnapshot {
  id: ModuleId;
  descriptor: ModuleDescriptor;
  installed: boolean;
  enabled: boolean;
  running: boolean;
  install_source?: ModuleInstallSource | null;
  binary_path?: string | null;
  version?: string | null;
  latest_version?: string | null;
  update_available: boolean;
  installing: boolean;
  install_progress?: number | null;
  last_error?: string | null;
  existing_data_detected: boolean;
  existing_data_count?: number | null;
  port?: number | null;
}

export interface ModuleActionRequest {
  source?: Exclude<ModuleInstallSource, "path" | "custom">;
  version?: string;
}

export interface ModuleActionResponse {
  id: ModuleId;
  installed: boolean;
  enabled: boolean;
  running: boolean;
  installing: boolean;
  install_source?: ModuleInstallSource | null;
  binary_path?: string | null;
  version?: string | null;
  message: string;
}

export interface ModuleRequiredPayload {
  error: "module_required";
  module: string;
  message: string;
  install_hint: string;
}
