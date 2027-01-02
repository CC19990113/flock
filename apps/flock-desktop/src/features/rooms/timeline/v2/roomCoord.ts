import type { ChatMessage, DeliveryRecord, HumanMessageRequest, RequestStatus, Room, StopRequestResponse } from "@/types";

export function memberKey(room: Room) {
  const ids = [...new Set(room.members)].sort();
  if (!room.default_cwd && !room.peer_models && !room.peer_sessions) return JSON.stringify(ids);
  return JSON.stringify([room.default_cwd, ids.map(id => [id, room.peer_models?.[id], room.peer_sessions?.[id]])]);
}

// Interaction permission and pause apply to a room. Drafts, attachment uploads,
// submission locks and operation identities belong to an individual channel.
export function createRoomInteraction() {
  const emptyDraft = (): HumanMessageRequest => ({ content: "", op_id: "", reply_strategy: "single" });
  const shared = { enabled: false, paused: undefined as boolean | undefined };
  const channels = new Map<string, ReturnType<typeof channelState>>();
  function changeRoom(change: Partial<typeof shared>) {
    Object.assign(shared, change);
    for (const channel of new Set(channels.values())) channel.update(change);
  }
  function channelState() {
    let state = { ...shared, draft: emptyDraft(), sending: false };
    const listeners = new Set<() => void>();
    function update(change: Partial<typeof state>) {
      state = { ...state, ...change };
      listeners.forEach(notify => notify());
    }
    return {
      getSnapshot: () => state,
      subscribe(notify: () => void) {
        listeners.add(notify);
        return () => { listeners.delete(notify); };
      },
      update,
      enable(enabled: boolean) { changeRoom({ enabled }); },
      setPaused(paused: boolean) { changeRoom({ paused }); },
      edit(change: Partial<Omit<HumanMessageRequest, "op_id">>) {
        update({ draft: { ...state.draft, ...change, op_id: crypto.randomUUID() } });
      },
      async send(draft: HumanMessageRequest, submit: () => Promise<unknown>) {
        if (!state.enabled || state.sending || state.draft !== draft) return;
        update({ sending: true });
        try {
          await submit();
          if (draft === state.draft) update({ draft: emptyDraft() });
        } finally {
          update({ sending: false });
        }
      },
    };
  }

  function forChannel(id: string, peers?: readonly string[], virtual = false) {
    // Stable roster IDs survive node metadata changes. Never alias two server
    // channels merely because their current member labels look alike.
    const draftKey = peers?.length ? JSON.stringify(["draft", ...[...peers].sort()]) : undefined;
    const key = virtual && draftKey ? draftKey : JSON.stringify(["id", id]);
    const promote = !virtual && id !== "main" && draftKey ? channels.get(draftKey) : undefined;
    const state = channels.get(key) ?? promote ?? channelState();
    channels.set(key, state);
    if (promote === state && draftKey) channels.delete(draftKey);
    return state;
  }
  function forOperation(opId: string) {
    if (!opId) return undefined;
    return [...channels.values()].find(entry => entry.getSnapshot().draft.op_id === opId);
  }
  return { ...forChannel("main"), forChannel, forOperation };
}

export type RoomInteraction = ReturnType<typeof createRoomInteraction>;
export type ChannelInteraction = ReturnType<RoomInteraction["forChannel"]>;

const identifier = (value: unknown) =>
  typeof value === "string" && value.trim() ? value.trim() : undefined;

function identifiers(value: unknown): string[] | undefined {
  if (!Array.isArray(value) || !value.every(id => identifier(id))) return undefined;
  return [...new Set(value.map(id => id.trim()))];
}

export function isRequestStatus(value: unknown): value is RequestStatus {
  return value === "pending_answer" || value === "pending_summary" || value === "delivered" ||
    value === "partial_success" || value === "failed" || value === "unconfirmed" || value === "stopped";
}

// A multi-target request has no single turn. Only an explicit request
// projection can establish its outcome, never a receipt or a quoted reply.
export function requestStage(message: ChatMessage): RequestStatus | "unknown" {
  if (message.request_stopped) return "stopped";
  return identifier(message.request_id) && isRequestStatus(message.request_status) ? message.request_status : "unknown";
}

export function rootRequestStage(message: ChatMessage) {
  if (identifier(message.root_request_id) && message.root_request_id !== message.request_id &&
      isRequestStatus(message.root_request_status)) return message.root_request_status;
}

export type StopStatus = NonNullable<StopRequestResponse["targets"]>[number]["stop_status"];

// Keep reopened history consistent with the Hub's per-delivery stop response.
// A dispatched or missing receipt does not confirm that external work stopped.
export function stopStatus(status?: DeliveryRecord["status"]): StopStatus {
  switch (status) {
    case "cancelled": return "stopped";
    case "failed": return "already_failed";
    case "delivered": return "already_received";
    default: return "unconfirmed";
  }
}

export function messageReceipts(message: ChatMessage, deliveries: readonly DeliveryRecord[] = []) {
  const records = new Map<string, DeliveryRecord>();
  for (const rows of [message.deliveries ?? [], deliveries]) {
    for (const row of rows) {
      if (row.room_id === message.room_id && row.message_id === message.id) {
        records.set(row.id, newerDelivery(records.get(row.id), row));
      }
    }
  }
  return [...records.values()];
}

export function roomDirection(message: ChatMessage, deliveries: readonly DeliveryRecord[] = []) {
  const targets = identifiers(message.targets);
  const receipts = messageReceipts(message, deliveries);
  const recorded = new Set(receipts.map(d => d.target_peer));
  // Mirror DeliveryStatus::is_pending, including a later retry. A receipt
  // cannot establish that the current reader claimed the delivery.
  const pending = identifiers(message.pending_for);
  const waiting = receipts.filter(d => ["queued", "waiting_idle", "debouncing"].includes(d.status));
  const pendingFor = pending && [...new Set([
    ...pending.filter(peer => !recorded.has(peer)), ...waiting.map(d => d.target_peer),
  ])];
  return {
    actor: identifier(message.actor),
    targets,
    replyTo: identifier(message.expected_reply_to),
    actionFor: pendingFor ?? identifiers(message.requires_action_for),
    pendingFor,
    claimedNow: typeof message.claimed_now === "boolean" ? message.claimed_now : undefined,
    required: typeof message.action_required === "boolean" ? message.action_required : undefined,
    request: identifier(message.request_id),
    turn: identifier(message.turn_id),
    stage: requestStage(message),
    rootStage: rootRequestStage(message),
    receipts,
    missing: targets?.filter(peer => !recorded.has(peer)) ?? [],
  };
}

// Break timestamp ties only. A newer retry can legitimately return to queued.
const DELIVERY_PROGRESS: Record<DeliveryRecord["status"], number> = {
  queued: 0, waiting_idle: 1, debouncing: 1, dispatched: 2, remote_waiting: 2,
  delivered: 3, failed: 3, cancelled: 3,
};

export function newerDelivery(current: DeliveryRecord | undefined, row: DeliveryRecord) {
  if (!current) return row;
  if (!Number.isFinite(row.updated_at)) return current;
  if (!Number.isFinite(current.updated_at)) return row;
  if (current.updated_at !== row.updated_at) return current.updated_at > row.updated_at ? current : row;
  if (current.attempts !== row.attempts) return current.attempts > row.attempts ? current : row;
  return DELIVERY_PROGRESS[current.status] > DELIVERY_PROGRESS[row.status] ? current : row;
}

export function stopAction(message: ChatMessage) {
  const requestId = identifier(message.request_id);
  if (!requestId) return undefined;
  return { kind: "stop" as const, requestId, message };
}

export type RoomControl = NonNullable<ReturnType<typeof stopAction>> | { kind: "pause" | "resume" };

// The response may include deliveries from pages the user has not loaded.
export function affectedTargets(room: Room, action: RoomControl, messages: readonly ChatMessage[],
  deliveries: readonly DeliveryRecord[], confirmed: readonly DeliveryRecord[] = []) {
  const expected = new Map<string, string[]>();
  if (action.kind === "stop") {
    for (const message of [action.message, ...messages]) {
      if (message.room_id === room.id && identifier(message.request_id) === action.requestId) {
        expected.set(message.id, identifiers(message.targets) ?? expected.get(message.id) ?? []);
      }
    }
  }
  const records = new Map<string, DeliveryRecord>();
  for (const d of confirmed) {
    if (d.room_id === room.id) records.set(d.id, newerDelivery(records.get(d.id), d));
  }
  for (const d of deliveries) {
    if (d.room_id !== room.id) continue;
    if (!records.has(d.id)) {
      if (action.kind === "stop" && !expected.has(d.message_id)) continue;
      if (action.kind !== "stop" && ["delivered", "failed", "cancelled"].includes(d.status)) continue;
    }
    records.set(d.id, newerDelivery(records.get(d.id), d));
  }
  const targets: { key: string; peer: string; delivery?: DeliveryRecord }[] = [];
  const recorded = new Set<string>();
  for (const d of records.values()) {
    targets.push({ key: d.id, peer: d.target_peer, delivery: d });
    recorded.add(JSON.stringify([action.kind === "stop" ? d.message_id : "", d.target_peer]));
  }
  if (action.kind !== "stop") expected.set("", room.members ?? []);
  for (const [messageId, peers] of expected) {
    for (const peer of peers) {
      const key = JSON.stringify([messageId, peer]);
      if (!recorded.has(key)) targets.push({ key, peer });
    }
  }
  return targets;
}
