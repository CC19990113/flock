import type { RoomStore } from "../features/rooms";
import { isRequestStatus, messageReceipts } from "../features/rooms/timeline/v2/roomCoord";
import { usageRank } from "../features/rooms/timeline/v2/tokenUsage";
import { subscribeWs } from "../runtime";
import { subscribeScope } from "../runtime/scope";
import type { ChatMessage, DeliveryRecord, RequestProjection, RequestStatus, Room } from "../types";

export type RoomChanges = Map<string, "activity" | "replace">;

const requestFields = [
  ["request_id", "request_status", "request_status_rev"],
  ["root_request_id", "root_request_status", "root_request_status_rev"],
] as const;
type RequestSource = RequestProjection & { room_id: string; request_stopped?: boolean };
type Outcome = { room: string; status: RequestStatus; rev?: number | null };
type RequestOutcomes = Map<string, Outcome>;

// Revisions are per request, independent of the delivery clock. A retry can
// move from a failed outcome back to waiting. Old Hubs only had three stages.
function newerOutcome(known: Outcome | undefined, next: Outcome): Outcome {
  if (!known) return next;
  if (known.status === "stopped" && next.status !== "stopped") return known;
  if (known.rev != null || next.rev != null) return (next.rev ?? -1) > (known.rev ?? -1) ? next : known;
  const stages = ["pending_answer", "pending_summary", "delivered", "stopped"];
  return stages.indexOf(next.status) > stages.indexOf(known.status) ? next : known;
}

function requestKey(room: string, id: string) {
  return JSON.stringify([room, id]);
}

function collectRequestOutcomes(previous: RequestOutcomes, rows: readonly RequestSource[], includeLegacyStops = false) {
  let outcomes = previous;
  for (const row of rows) {
    for (const [id, status, rev] of requestFields) {
      const request = row[id];
      const stopped = includeLegacyStops && id === "request_id" && row.request_stopped;
      const value = stopped ? "stopped" : row[status];
      if (!request?.trim() || !isRequestStatus(value)) continue;
      const key = requestKey(row.room_id, request);
      const known = outcomes.get(key);
      const candidate = { room: row.room_id, status: value, rev: row[rev] };
      const next = stopped && known?.status !== "stopped" ? candidate : newerOutcome(known, candidate);
      if (known === next) continue;
      if (outcomes === previous) outcomes = new Map(previous);
      outcomes.set(key, next);
    }
  }
  return outcomes;
}

function applyRequestOutcomes(message: ChatMessage, outcomes: RequestOutcomes) {
  let result = message;
  for (const [id, status, rev] of requestFields) {
    const request = message[id];
    const latest = request && outcomes.get(requestKey(message.room_id, request));
    if (!latest || (latest.status === message[status] && latest.rev === message[rev])) continue;
    if (result === message) result = { ...message };
    result[status] = latest.status;
    result[rev] = latest.rev;
  }
  return result;
}

type RoomHistory = { messages: ChatMessage[]; outcomes: RequestOutcomes };
type RoomHistoryUpdate = ((previous: ChatMessage[]) => ChatMessage[])
  | { deliveries: DeliveryRecord[] } | { removed: Set<string> };

// Delivery events can precede a message and fall out of the next queue
// snapshot. Keep the first valid projection for a revision across transports.
// Children publish their own and their root's outcomes independently.
export function updateRoomHistory(prev: RoomHistory, update: RoomHistoryUpdate): RoomHistory {
  if ("removed" in update) {
    return {
      messages: prev.messages.filter(message => !update.removed.has(message.room_id)),
      outcomes: new Map([...prev.outcomes].filter(([, outcome]) => !update.removed.has(outcome.room))),
    };
  }
  const messages = typeof update === "function" ? update(prev.messages) : prev.messages;
  const outcomes = collectRequestOutcomes(prev.outcomes, "deliveries" in update ? update.deliveries : messages, true);
  if (outcomes === prev.outcomes && messages === prev.messages) return prev;
  return {
    outcomes,
    messages: outcomes.size ? messages.map(message => applyRequestOutcomes(message, outcomes)) : messages,
  };
}

// A push and a history read may carry different projections of the same
// immutable message. Missing fields on one transport cannot erase ownership
// or cause a delayed page to relabel a delivered request as pending.
export function mergeRoomMessage(known: ChatMessage | undefined, incoming: ChatMessage): ChatMessage {
  if (!known) return incoming;
  if (known.room_id !== incoming.room_id || known.id !== incoming.id ||
      (known.channel_id && incoming.channel_id && known.channel_id !== incoming.channel_id) ||
      (known.request_id && incoming.request_id && known.request_id !== incoming.request_id) ||
      (known.root_request_id && incoming.root_request_id && known.root_request_id !== incoming.root_request_id)) return known;
  const merged = { ...incoming, ...known };
  for (const key of ["request_id", "root_request_id", "turn_id", "parent_turn_id", "round_id",
    "return_channel_id", "return_message_id", "return_peer", "return_session", "source_message_id",
    "actor", "expected_reply_to"] as const) {
    if (known[key] == null && incoming[key] != null) merged[key] = incoming[key];
  }
  for (const [id, status, rev] of requestFields) {
    // Never combine an orphaned status with an identity or revision from a
    // different frame when filling in missing metadata.
    merged[status] = known[id] ? known[status] : undefined;
    merged[rev] = known[id] ? known[rev] : undefined;
  }
  if (usageRank(incoming.token_usage) > usageRank(known.token_usage)) merged.token_usage = incoming.token_usage;
  if (!known.attachments?.length && incoming.attachments?.length) merged.attachments = incoming.attachments;
  // The Hub can promote the fallback or keep its original text alongside a
  // different explicit final. Both decisions are terminal for this message ID.
  if (incoming.purpose && (!known.purpose || (known.purpose === "answer" &&
      (incoming.purpose === "final" || incoming.purpose === "message")))) {
    merged.purpose = incoming.purpose;
  }
  if (incoming.request_stopped) merged.request_stopped = true;
  if (!known.targets?.length && incoming.targets?.length) merged.targets = incoming.targets;
  if (incoming.deliveries) merged.deliveries = messageReceipts(known, incoming.deliveries);
  return applyRequestOutcomes(merged, collectRequestOutcomes(new Map(), [known, incoming]));
}

// A cleared room can still carry a revision. An unversioned null cannot
// supersede a known summary, and a new authority can restart the sequence.
export function compareRoomSummary(a: Room, b: Room): number {
  return (a.authority_epoch ?? 0) - (b.authority_epoch ?? 0) ||
    (a.summary?.rev ?? a.summary_rev ?? -1) - (b.summary?.rev ?? b.summary_rev ?? -1);
}

export function withRoomSummary(room: Room, source: Room): Room {
  return {
    ...room,
    summary: source.summary,
    summary_rev: source.summary_rev,
    authority_epoch: source.authority_epoch,
    authority_hub_id: source.authority_hub_id,
  };
}

// A message can precede the first list and create a placeholder. It updates
// the clock only, whereas a full room event (including deletion) wins outright.
export function mergeRoomList(list: Room[], live: Room[], changes: RoomChanges): Room[] {
  const latest = new Map(live.map(room => [room.id, room]));
  const merged = new Map<string, Room>();
  for (const listed of list) {
    const current = latest.get(listed.id);
    // A legacy full snapshot with no revision is the only way an old Hub
    // can report a clear. Never let one erase a versioned clear or update.
    const legacyClear = !listed.summary && listed.summary_rev === undefined &&
      current?.summary_rev === undefined && !current?.authority_epoch && !listed.authority_epoch;
    const next = current && !legacyClear && compareRoomSummary(listed, current) <= 0
      ? withRoomSummary(listed, current) : listed;
    merged.set(listed.id, current && current.updated_at > next.updated_at
      ? { ...next, updated_at: current.updated_at } : next);
  }
  for (const [id, change] of changes) {
    const current = latest.get(id);
    const listed = merged.get(id);
    if (!current) merged.delete(id);
    else if (change === "activity" && listed) {
      merged.set(id, { ...listed, updated_at: Math.max(listed.updated_at, current.updated_at) });
    } else merged.set(id, current);
  }
  return [...merged.values()];
}

// Both routes consume the same per-scope reducer. React can detach and reattach
// this effect in StrictMode, so only a retired scope permanently disposes it.
export function bindRoomStore(store: RoomStore) {
  const stop = subscribeWs(store.dispatch);
  const detach = subscribeScope(store.dispose);
  return () => {
    stop();
    detach();
  };
}
