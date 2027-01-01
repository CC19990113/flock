import type { ChatMessage, DeliveryRecord } from "@/types";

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
