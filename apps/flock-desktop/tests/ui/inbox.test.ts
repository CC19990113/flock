import { expect, it } from "vitest";
import { selectInbox } from "../../src/features/inbox/model";
import { approval, empty, goal, task } from "./inboxFixtures";


it("projects a single pending request with its room, excluding private details and closed requests", () => {
  const items = selectInbox({ ...empty, approvals: [
    approval, { ...approval },
    { ...approval, id: "old", status: "expired" },
    { ...approval, id: "resolved", status: "denied" },
    { ...approval, id: "stale", status: "approved" }, { ...approval, id: "stale" },
  ] });
  expect(items).toHaveLength(1);
  expect(items[0]).toMatchObject({
    kind: "approval", title: approval.title, target: { tab: "rooms", roomId: "room" },
  });
  expect(JSON.stringify(items)).not.toContain(approval.detail);
});

it("routes the latest open Goal decisions to their exact goal and task", () => {
  const pending = goal([task("needs_input"), task("failed"), task("needs_review"), task("done")]);
  const items = selectInbox({ ...empty, goals: [pending, pending] });
  expect(items.map(i => i.kind).sort()).toEqual(["confirmation", "failure", "input"]);
  expect(items.find(i => i.kind === "input")?.target).toEqual({ tab: "goals", goalId: "goal", taskId: "needs_input" });
  for (const state of ["completed", "cancelled"] as const) {
    expect(selectInbox({ ...empty, goals: [goal(pending.tasks, state), pending] })).toEqual([]);
  }
  expect(selectInbox({ ...empty, goals: [goal([], "pending_approval")] })[0]?.kind).toBe("approval");
  expect(selectInbox({ ...empty, goals: [goal([], "failed")] })[0]?.kind).toBe("failure");
  expect(selectInbox({ ...empty, goals: [goal([], "needs_attention")] })[0]?.kind).toBe("confirmation");
});

it("collapses blocked notifications and discards replaced, unlocatable or ended alerts", () => {
  const alert = { room_id: "room", peer_id: "peer", session_id: "session", reason: "Check client" };
  const alerts = [alert, alert, { ...alert, room_id: null }];
  const source = { ...empty, approvalAlerts: alerts };
  expect(selectInbox(source)).toMatchObject([{
    source: "blocked", kind: "confirmation", target: { tab: "rooms", roomId: "room" },
  }]);
  expect(selectInbox({ ...source, approvals: [approval] })).toHaveLength(1);
  expect(selectInbox({ ...source, approvals: [{ ...approval, status: "approved" }] })).toEqual([]);
  expect(selectInbox({ ...source, sessions: [{ ...alert, run_state: "idle", updated_at: 11 }] })).toEqual([]);
  expect(selectInbox({ ...source, approvalAlerts: ["first", "second"].map(request_id => ({ ...alert, request_id })) })).toHaveLength(2);
});

it("locates failed deliveries beyond the old queue window without duplicating a failed task", () => {
  const failed = {
    id: "delivery", status: "failed", room_id: "room", message_id: "message", attempts: 1,
    from_peer: "peer", target_peer: "other", updated_at: 10, created_at: 5, session_strategy: { kind: "auto" },
  } as const;
  const source = { ...empty, deliveries: [failed, failed] };
  expect(selectInbox(source)).toMatchObject([{
    source: "delivery", kind: "failure", target: { tab: "rooms", roomId: "room", messageId: "message" },
  }]);
  expect(selectInbox({ ...source, deliveries: [{ ...failed, status: "delivered", updated_at: 11 }, failed] })).toEqual([]);
  expect(selectInbox({ ...source, goals: [goal([{ ...task("failed"), delivery_id: failed.id }])] }))
    .toMatchObject([{ source: "goal" }]);
});

it("classifies structured questions as input and keeps the projection read-only", () => {
  const question = { ...approval, kind: "elicitation" as const };
  expect(selectInbox({ ...empty, approvals: [question] })).toMatchObject([
    { source: "approval", kind: "input", target: { tab: "rooms", roomId: "room" } },
  ]);
});
