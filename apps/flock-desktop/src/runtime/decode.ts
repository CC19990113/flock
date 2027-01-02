import type { StatusResponse, WsUiEvent } from "../types";

type Row = Record<string, unknown>;
type Guard = (value: unknown) => boolean;
const record = (value: unknown): value is Row =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const strings = (...keys: string[]) => (value: unknown): value is Row =>
  record(value) && keys.every((key) => typeof value[key] === "string");
const list = (value: unknown, valid: Guard) => Array.isArray(value) && value.every(valid);

// Check identities, collections and fields consumed by the shared reducers.
// Keep additive fields and valid empty arrays, never partially salvage a bad list.
const identified = strings("id");
const optionalId = (id: unknown) => id === undefined || (typeof id === "string" && id.trim() !== "");
// Queue placeholders are valid transport keys, never reusable sessions.
export function isConcreteSessionId(id: unknown): id is string {
  if (typeof id !== "string") return false;
  const key = id.trim();
  return !!key && key !== "__new__" && !key.startsWith("__new__:");
}
const peer = (v: unknown) => identified(v) && strings("kind")(v.endpoint) && optionalId(v.remote_node_id);
const isString = (value: unknown) => typeof value === "string";
const optionalString = (value: unknown) => value == null || typeof value === "string";
const count = (v: unknown) => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;
const roomSummary = (v: unknown) => record(v) && isString(v.content) &&
  ["completed", "open_issues", "next_steps"].every((key) => list(v[key], isString)) &&
  isString(v.updated_by) && Number.isFinite(v.updated_at) && count(v.rev) &&
  optionalString(v.conclusion) && optionalString(v.source_message_id) &&
  optionalString(v.idempotency_key);
const room = (v: unknown) => strings("id", "title")(v) &&
  (v.members === undefined || list(v.members, isString)) &&
  (v.default_cwd === undefined || isString(v.default_cwd)) &&
  (v.worktree_id === undefined || isString(v.worktree_id)) &&
  (v.peer_sessions === undefined || (record(v.peer_sessions) && Object.values(v.peer_sessions).every(isString))) &&
  (v.peer_models === undefined || (record(v.peer_models) && Object.values(v.peer_models).every(isString))) &&
  (v.summary === undefined || v.summary === null || roomSummary(v.summary)) &&
  (v.summary_rev === undefined || count(v.summary_rev)) &&
  optionalString(v.authority_hub_id) &&
  (v.authority_epoch === undefined || count(v.authority_epoch));
const worktree = (v: unknown) => record(v) && strings("id", "path")(v.record);
const session = strings("peer_id", "session_id", "run_state");
const tokenUsage = (value: unknown) => value == null || record(value);
const optionalIdentity = (value: unknown) => value == null || optionalId(value);
const optionalFlag = (value: unknown) => value == null || typeof value === "boolean";
const requestProjection = (v: Row) => optionalIdentity(v.request_id) && optionalIdentity(v.root_request_id) &&
  optionalString(v.request_status) && optionalString(v.root_request_status) &&
  (v.request_status_rev == null || count(v.request_status_rev)) &&
  (v.root_request_status_rev == null || count(v.root_request_status_rev));
const delivery = (v: unknown): v is Row =>
  strings("id", "message_id", "room_id", "from_peer", "target_peer", "status")(v) && requestProjection(v);
const message = (v: unknown) => strings("id", "room_id", "from_peer", "content")(v) &&
  optionalId(v.id) && optionalId(v.room_id) && optionalId(v.channel_id) &&
  (v.message_id === undefined || v.message_id === v.id) &&
  [v.source_message_id, v.actor, v.expected_reply_to,
    v.turn_id, v.parent_turn_id, v.round_id, v.return_channel_id, v.return_message_id,
    v.return_peer, v.return_session].every(optionalIdentity) &&
  [v.targets, v.requires_action_for, v.pending_for].every(ids => ids == null ||
    list(ids, id => typeof id === "string" && id.trim() !== "")) &&
  optionalFlag(v.claimed_now) && optionalFlag(v.action_required) &&
  requestProjection(v) && optionalString(v.purpose) &&
  (v.request_stopped === undefined || typeof v.request_stopped === "boolean") &&
  (v.deliveries === undefined || list(v.deliveries, row => delivery(row) &&
    row.room_id === v.room_id && row.message_id === v.id)) &&
  optionalString(v.from_session) && optionalString(v.reply_to) && list(v.attachments, strings("name")) &&
  tokenUsage(v.token_usage);
const goal = (v: unknown) => record(v) && strings("id", "status")(v.goal) &&
  list(v.tasks, strings("id", "status")) && list(v.recent_events, record);
const node = strings("node_id");
const pair = strings("request_id", "from_name", "verification_code");
const roomApproval = (v: unknown) =>
  strings("id", "room_id", "peer_id", "source", "kind", "title", "detail", "status")(v) &&
  optionalString(v.session_id) &&
  optionalString(v.payload_json) &&
  optionalString(v.decision_note) &&
  optionalString(v.scope) &&
  Number.isFinite(v.created_at);

const roomChannel = (v: unknown) =>
  strings("room_id", "channel_id", "canonical_key_json", "display_label", "created_by")(v) &&
  typeof v.channel_id === "string" && v.channel_id.trim() !== "" &&
  (v.channel_id !== "main" || v.canonical_key_json === "[]") &&
  Number.isSafeInteger(v.created_at) && count(v.message_count) &&
  (v.last_at == null || Number.isSafeInteger(v.last_at));
const runStatus = (v: unknown) =>
  v === "succeeded" || v === "partial" || v === "failed" || v === "skipped_paused";
const trigger = (v: unknown) => record(v) && (
  (v.kind === "once" && Number.isSafeInteger(v.run_at_ms)) ||
  (v.kind === "interval" && typeof v.every_secs === "number" && count(v.every_secs) && v.every_secs >= 10) ||
  (v.kind === "cron" && isString(v.expr) && optionalString(v.timezone))
);
const target = (v: unknown) => {
  if (!strings("peer_id")(v) || !record(v.session_strategy)) return false;
  const s = v.session_strategy;
  return s.kind === "auto" ||
    (s.kind === "new" && optionalString(s.title) && optionalString(s.cwd)) ||
    (s.kind === "existing" && isString(s.session_id) &&
      (s.fallback_to_new === undefined || typeof s.fallback_to_new === "boolean"));
};
const schedule = (v: unknown) => strings("id", "name", "prompt")(v) && typeof v.enabled === "boolean" &&
  trigger(v.trigger) && list(v.targets, target) &&
  (v.room_mode === "reuse_bound_room" || v.room_mode === "new_room_per_run") &&
  count(v.run_count) && Number.isSafeInteger(v.created_at) && Number.isSafeInteger(v.updated_at) &&
  [v.room_id, v.default_cwd, v.last_room_id, v.last_message_id, v.last_error].every(optionalString) &&
  [v.next_run_at, v.last_run_at].every(t => t == null || Number.isSafeInteger(t)) &&
  (v.last_run_status == null || runStatus(v.last_run_status));
const scheduleRun = (v: unknown) => strings("id", "schedule_id")(v) &&
  Number.isSafeInteger(v.triggered_at) && typeof v.manual === "boolean" && runStatus(v.status) &&
  count(v.target_count) && count(v.dispatched_count) && list(v.delivery_ids, isString) &&
  [v.room_id, v.message_id, v.error].every(optionalString);

export function decodeList<T>(value: unknown, key: string, valid: Guard = identified): T[] {
  const rows = record(value) ? value[key] : value;
  if (!list(rows, valid)) throw new Error(`Invalid list response: ${key}`);
  return rows as T[];
}

export const rows = {
  peer, room, roomChannel, worktree, session, message, delivery, target, goal, schedule, scheduleRun, node,
  approval: roomApproval,
  invite: strings("invite_id"),
  source: strings("source"),
  hit: (v: unknown) => strings("snippet")(v) && message(v.message),
};

function isStatus(value: unknown): value is StatusResponse {
  return record(value) && typeof value.paused === "boolean" && Number.isFinite(value.uptime_secs) &&
    optionalId(value.local_node_id) && list(value.peers, peer);
}

export function decodeStatus(value: unknown): StatusResponse {
  if (!isStatus(value)) throw new Error("Invalid status response");
  return value;
}

export function decodeFederation<T>(value: T): T {
  if (!record(value) || !record(value.config) || !list(value.hubs, identified) ||
      !list(value.discovered_lan_nodes, node) || !list(value.pending_pair_requests, pair)) {
    throw new Error("Invalid federation response");
  }
  return value;
}

// A new wire variant must be accounted for here before it reaches any listener.
const payloads: Record<WsUiEvent["type"], Guard> = {
  snapshot: (v) => record(v) && typeof v.paused === "boolean" &&
    list(v.peers, peer) && list(v.sessions, session) && list(v.rooms, room) &&
    list(v.deliveries, delivery) && (v.goals === undefined || list(v.goals, goal)) &&
    (v.schedules === undefined || list(v.schedules, schedule)),
  peer_updated: peer,
  session_updated: session,
  sessions_batch: (v) => strings("peer_id")(v) &&
    list(v.sessions, (item) => session(item) && item.peer_id === v.peer_id),
  message_created: message,
  message_updated: message,
  room_updated: room,
  room_deleted: identified,
  delivery_updated: delivery,
  stream_delta: (v) => strings("peer_id", "session_id", "delta")(v) &&
    optionalString(v.room_id) && optionalIdentity(v.channel_id) && optionalString(v.message_id),
  approval_blocked: strings("peer_id", "session_id", "reason"),
  approval_requested: roomApproval,
  approval_resolved: roomApproval,
  pause_changed: (v) => record(v) && typeof v.paused === "boolean",
  sleep_changed: (v) => record(v) && typeof v.sleeping === "boolean" &&
    Number.isFinite(v.idle_sleep_minutes),
  session_graph_progress: (v) => strings("run_id", "phase")(v) &&
    Number.isFinite(v.total_sessions) && Number.isFinite(v.processed_sessions) &&
    list(v.per_source, record) && list(v.recent_items, (item) => typeof item === "string"),
  goal_updated: goal,
  goal_attention: strings("goal_id", "goal_title", "kind", "message"),
  goal_deleted: identified,
  schedule_updated: schedule,
  schedule_deleted: identified,
  schedule_run_recorded: scheduleRun,
  command_logged: (v) => strings("id", "command")(v) && Number.isFinite(v.seq),
  command_logs_cleared: () => true,
  federation_updated: () => true,
  federation_pair_requested: pair,
  federation_lan_updated: (v) => list(v, node),
};

export const WS_EVENT_TYPES = Object.freeze(Object.keys(payloads) as WsUiEvent["type"][]);

export function decodeWsEvent(value: unknown): WsUiEvent | null {
  if (!record(value) || typeof value.type !== "string" ||
      !Object.prototype.hasOwnProperty.call(payloads, value.type)) return null;
  // Legacy pushes may omit either field. Defaults only apply to absent
  // fields, so explicit nulls or malformed collections still fail validation.
  let event = value;
  if (value.type === "message_created" && record(value.payload) &&
      (value.payload.channel_id === undefined || value.payload.attachments === undefined)) {
    event = { ...value, payload: {
      ...value.payload,
      channel_id: value.payload.channel_id === undefined ? "main" : value.payload.channel_id,
      attachments: value.payload.attachments === undefined ? [] : value.payload.attachments,
    } };
  }
  if (!payloads[value.type as WsUiEvent["type"]](event.payload)) return null;
  return event as WsUiEvent;
}
