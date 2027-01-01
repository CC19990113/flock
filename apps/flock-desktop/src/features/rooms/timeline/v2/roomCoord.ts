import type { ChatMessage, DeliveryRecord, HumanMessageRequest, Room } from "@/types";

export const memberKey = (room: Room) => JSON.stringify([...new Set(room.members)].sort());

// Owned by one desktop connection and one room, outside the keyed timeline.
export function createRoomInteraction() {
  const emptyDraft = (): HumanMessageRequest => ({ content: "", op_id: "", reply_strategy: "single" });
  let state = { enabled: false, draft: emptyDraft(), sending: false, paused: undefined as boolean | undefined };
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
    enable(enabled: boolean) { update({ enabled }); },
    edit(change: Partial<Omit<HumanMessageRequest, "op_id">>) {
      if (!state.sending) update({ draft: { ...state.draft, ...change, op_id: crypto.randomUUID() } });
    },
    setPaused(paused: boolean) { update({ paused }); },
    async send(draft: HumanMessageRequest, submit: () => Promise<void>) {
      if (!state.enabled || state.sending || state.draft !== draft) return;
      update({ sending: true });
      try {
        await submit();
        update({ draft: emptyDraft() });
      } finally {
        update({ sending: false });
      }
    },
  };
}

export type RoomInteraction = ReturnType<typeof createRoomInteraction>;

const identifier = (value: unknown) =>
  typeof value === "string" && value.trim() ? value.trim() : undefined;

function identifiers(value: unknown): string[] | undefined {
  if (!Array.isArray(value) || !value.every(id => identifier(id))) return undefined;
  return [...new Set(value.map(id => id.trim()))];
}

// Delivery acceptance and a direct reply are not final request outcomes.
export function requestStage(message: ChatMessage): NonNullable<ChatMessage["request_status"]> | "unknown" {
  if (!identifier(message.request_id) || !identifier(message.turn_id)) return "unknown";
  switch (message.request_status) {
    case "pending_answer":
    case "pending_summary":
    case "delivered":
      return message.request_status;
    default:
      return "unknown";
  }
}

export function roomDirection(message: ChatMessage, deliveries: readonly DeliveryRecord[] = []) {
  const targets = identifiers(message.targets);
  const receipts = deliveries.filter(d => d.room_id === message.room_id && d.message_id === message.id);
  const recorded = new Set(receipts.map(d => d.target_peer));
  return {
    actor: identifier(message.actor),
    targets,
    replyTo: identifier(message.expected_reply_to),
    actionFor: identifiers(message.requires_action_for),
    required: typeof message.action_required === "boolean" ? message.action_required : undefined,
    request: identifier(message.request_id),
    turn: identifier(message.turn_id),
    stage: requestStage(message),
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
