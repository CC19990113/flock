import { createGoalSync } from "../../goalSync";
import type { ApprovalBlockedPayload, DeliveryRecord, GoalDetail, RoomApproval, SessionRef } from "../../types";

export interface InboxSources {
  readonly approvals: readonly RoomApproval[];
  readonly approvalAlerts: readonly ApprovalBlockedPayload[];
  readonly goals: readonly GoalDetail[];
  readonly deliveries: readonly DeliveryRecord[];
  readonly sessions: readonly SessionRef[];
}

type RoomTarget = Readonly<{ tab: "rooms"; roomId: string; messageId?: string }>;

/** Read-only projection for desktop and mobile. No callbacks, payloads or answer drafts. */
export type InboxItem = Readonly<{
  key: string;
  title: string;
  updatedAt: number;
  kind: "approval" | "input" | "confirmation" | "failure";
} & (
  | { source: "approval"; target: RoomTarget; approvalId: string }
  | { source: "blocked" | "delivery"; target: RoomTarget }
  | {
      source: "goal";
      target: Readonly<{ tab: "goals"; goalId: string; taskId?: string }>;
      dispatch?: RoomTarget;
    }
)>;

export function selectInbox(sources: InboxSources): readonly InboxItem[] {
  const items: InboxItem[] = [];
  const requests = new Map<string, RoomApproval>();
  for (const row of sources.approvals) {
    if (requests.get(row.id)?.status === "pending" || !requests.has(row.id)) requests.set(row.id, row);
  }
  for (const row of requests.values()) {
    if (row.status !== "pending" || row.resolved_at != null || !row.id.trim() || !row.room_id.trim()) continue;
    items.push({
      key: JSON.stringify(["approval", row.id]), source: "approval", approvalId: row.id,
      kind: row.kind === "elicitation" ? "input" : "approval", title: row.title, updatedAt: row.created_at,
      target: { tab: "rooms", roomId: row.room_id },
    });
  }
  const seen = new Set<string>();
  for (const alert of sources.approvalAlerts) {
    const { room_id: roomId, peer_id: peer, session_id: session, request_id: id } = alert;
    if (!roomId?.trim() || !peer.trim() || !session.trim()) continue;
    const key = JSON.stringify(["blocked", roomId, peer, session, id || null]);
    const current = sources.sessions.find(s => s.peer_id === peer && s.session_id === session);
    if (seen.has(key) || (current && current.run_state !== "waiting_approval")) continue;
    if (sources.approvals.some(row => row.room_id === roomId && row.peer_id === peer &&
      (id ? row.id === id : row.session_id === session))) continue;
    seen.add(key);
    items.push({
      key, source: "blocked", kind: "confirmation", title: "@" + peer,
      updatedAt: current?.updated_at ?? 0, target: { tab: "rooms", roomId },
    });
  }
  const taskFailures = new Set<string>();
  for (const { goal, tasks } of createGoalSync().snapshot([...sources.goals])) {
    if (goal.status === "completed" || goal.status === "cancelled") continue;
    const target = { tab: "goals", goalId: goal.id } as const;
    const start = items.length;
    for (const task of tasks) {
      if (task.goal_id !== goal.id) continue;
      const kind = task.status === "needs_input" ? "input" : task.status === "needs_review" ? "confirmation"
        : task.status === "failed" ? "failure" : null;
      if (!kind) continue;
      if (kind === "failure" && task.delivery_id) taskFailures.add(task.delivery_id);
      items.push({
        key: JSON.stringify(["goal", goal.id, task.id]), source: "goal", kind,
        target: { ...target, taskId: task.id }, title: task.title, updatedAt: task.updated_at,
        dispatch: task.dispatch_message_id?.trim() && goal.room_id?.trim()
          ? { tab: "rooms", roomId: goal.room_id, messageId: task.dispatch_message_id } : undefined,
      });
    }
    const kind = goal.status === "pending_approval" ? "approval" : goal.status === "failed" ? "failure"
      : goal.status === "needs_attention" ? "confirmation" : null;
    if (kind && (kind === "approval" || items.length === start)) {
      items.push({
        key: JSON.stringify(["goal", goal.id]), source: "goal", kind,
        target, title: goal.title, updatedAt: goal.updated_at,
      });
    }
  }
  const deliveries = new Map<string, DeliveryRecord>();
  for (const row of sources.deliveries) {
    const old = deliveries.get(row.id);
    if (!old || old.updated_at < row.updated_at || (old.updated_at === row.updated_at && old.status === "failed")) {
      deliveries.set(row.id, row);
    }
  }
  for (const row of deliveries.values()) {
    if (row.status !== "failed" || taskFailures.has(row.id) || !row.room_id.trim() || !row.message_id.trim()) continue;
    items.push({
      key: JSON.stringify(["delivery", row.id]), source: "delivery", kind: "failure",
      title: "@" + row.from_peer + " → @" + row.target_peer, updatedAt: row.updated_at,
      target: { tab: "rooms", roomId: row.room_id, messageId: row.message_id },
    });
  }
  return items.sort((a, b) => b.updatedAt - a.updatedAt);
}
