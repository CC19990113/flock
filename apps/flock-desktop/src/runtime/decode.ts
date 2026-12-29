import type { WsUiEvent } from "../types";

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
const peer = (v: unknown) => identified(v) && strings("kind")(v.endpoint);
const isString = (value: unknown) => typeof value === "string";
const room = (v: unknown) => strings("id", "title")(v) &&
  (v.members === undefined || list(v.members, isString)) &&
  (v.default_cwd === undefined || isString(v.default_cwd)) &&
  (v.worktree_id === undefined || isString(v.worktree_id)) &&
  (v.peer_sessions === undefined || (record(v.peer_sessions) && Object.values(v.peer_sessions).every(isString)));
const worktree = (v: unknown) => record(v) && strings("id", "path")(v.record);
const session = strings("peer_id", "session_id", "run_state");
const optionalString = (value: unknown) => value == null || typeof value === "string";
const message = (v: unknown) => strings("id", "room_id", "from_peer", "content")(v) &&
  optionalString(v.from_session) && optionalString(v.reply_to) && list(v.attachments, strings("name"));
const delivery = strings("id", "message_id", "room_id", "from_peer", "target_peer", "status");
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

export function decodeList<T>(value: unknown, key: string, valid: Guard = identified): T[] {
  const rows = record(value) ? value[key] : value;
  if (!list(rows, valid)) throw new Error(`Invalid list response: ${key}`);
  return rows as T[];
}

export const rows = {
  peer, room, worktree, session, message, delivery, goal, node,
  approval: roomApproval,
  invite: strings("invite_id"),
  source: strings("source"),
  hit: (v: unknown) => strings("snippet")(v) && message(v.message),
};

export function decodeStatus<T>(value: T): T {
  if (!record(value) || typeof value.paused !== "boolean" ||
      !Number.isFinite(value.uptime_secs) || !list(value.peers, peer)) {
    throw new Error("Invalid status response");
  }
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
    list(v.deliveries, delivery) && (v.goals === undefined || list(v.goals, goal)),
  peer_updated: peer,
  session_updated: session,
  sessions_batch: (v) => strings("peer_id")(v) &&
    list(v.sessions, (item) => session(item) && item.peer_id === v.peer_id),
  message_created: message,
  room_updated: room,
  room_deleted: identified,
  delivery_updated: delivery,
  stream_delta: (v) => strings("peer_id", "session_id", "delta")(v) &&
    optionalString(v.room_id) && optionalString(v.message_id),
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
  return payloads[value.type as WsUiEvent["type"]](value.payload) ? value as WsUiEvent : null;
}
