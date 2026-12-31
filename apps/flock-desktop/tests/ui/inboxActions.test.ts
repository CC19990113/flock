import { expect, it, vi } from "vitest";
import { selectInbox, type InboxSources } from "../../src/features/inbox/model";
import { createInboxWriter, decisionFor, type Decision, type InboxModel } from "../../src/features/inbox/actions";
import { approval, empty, goal, task } from "./inboxFixtures";

const sources: InboxSources = {
  ...empty, approvals: [approval], goals: [goal([task("needs_input"), task("needs_review"), task("failed")])],
};
const model = {
  ...sources, online: true, sleeping: false, authSyncing: false, reconnecting: false,
  showWebUnlockCard: false, paused: false, failedReads: [] as string[],
  handleResolveApproval: vi.fn(async () => ({ ...approval, status: "approved" as const })),
  handleControlGoal: vi.fn(async () => {}),
};

it("only offers supported decisions with a live writer, current data and an explicit action", () => {
  const decisions = (source: Partial<typeof model>) => {
    const current = { ...model, ...source };
    return selectInbox(current).map(item => decisionFor(current, item)?.type).filter(Boolean);
  };
  expect(decisions({})).toEqual(["answer", "review", "retry", "room"]);
  for (const change of [
    { sleeping: true }, { online: false }, { reconnecting: true }, { showWebUnlockCard: true },
    { authSyncing: true }, { paused: true }, { handleControlGoal: undefined, handleResolveApproval: undefined },
  ]) expect(decisions(change)).toEqual([]);
  expect(decisions({ failedReads: ["goals"] })).toEqual(["room"]);
  expect(decisions({ failedReads: ["rooms"] })).toEqual(["answer", "review", "retry"]);
  expect(decisions({ goals: [goal([], "pending_approval")] })).toEqual(["plan", "room"]);
  expect(decisions({
    goals: [goal([{ ...task("needs_input"), question: "" }, { ...task("failed"), loop: {} as never }])],
    approvals: [{ ...approval, source: "adapter_blocked" }, { ...approval, id: "ask", kind: "elicitation" }],
  })).toEqual([]);
});

function setup() {
  const live: InboxModel = {
    ...model, handleResolveApproval: vi.fn(async () => ({ ...approval, status: "approved" as const })),
    handleControlGoal: vi.fn(async () => {}),
  };
  const current = () => live;
  const read = {
    listRoomApprovals: vi.fn(async () => [approval]),
    getGoal: vi.fn(async () => live.goals[0]),
  };
  const decision = (type: Decision["type"]) =>
    selectInbox(live).map(item => decisionFor(live, item)).find(d => d?.type === type)!;
  const writer = createInboxWriter();
  return { live, decision, read, submit: (d: Decision, input: Parameters<typeof writer.submit>[1]) =>
    writer.submit(d, input, current, read) };
}

it("locks an approval before rechecking it, resolves once, and rejects later replays", async () => {
  const { live, decision, read, submit } = setup();
  const row = decision("room");
  const first = submit(row, { action: "approve" });
  expect(await submit(row, { action: "deny" })).toBe("busy");
  expect(await first).toBe("submitted");
  expect(await submit(row, { action: "approve" })).toBe("changed");
  expect(read.listRoomApprovals).toHaveBeenCalledWith("room", "pending");
  expect(live.handleResolveApproval).toHaveBeenCalledTimes(1);
  expect(live.handleResolveApproval).toHaveBeenCalledWith("request", { decision: "approve", scope: "once" });
});

it("keeps a failed answer editable and retries only the corrected text after another read", async () => {
  const { submit, live, decision, read } = setup();
  const row = decision("answer");
  vi.mocked(live.handleControlGoal!).mockRejectedValueOnce(new Error());
  expect(await submit(row, { action: "answer", text: "  " })).toBe("invalid");
  expect(await submit(row, { action: "approve" })).toBe("invalid");
  expect(await submit(row, { action: "answer", text: "Old" })).toBe("failed");
  const corrected = submit(row, { action: "answer", text: " Updated " });
  expect(await submit(decision("review"), { action: "approve" })).toBe("busy");
  expect(await corrected).toBe("submitted");
  expect(read.getGoal).toHaveBeenCalledTimes(2);
  expect(live.handleControlGoal).toHaveBeenCalledTimes(2);
  expect(live.handleControlGoal).toHaveBeenLastCalledWith("goal", { action: "answer", task_id: "needs_input", text: "Updated" });
  expect(await submit(row, { action: "answer", text: "Duplicate" })).toBe("changed");
});

it("distinguishes whole-plan approval from task confirmation and explicit task retry", async () => {
  const { submit, live, decision } = setup();
  expect(await submit(decision("review"), { action: "retry" })).toBe("invalid");
  expect(await submit(decision("review"), { action: "approve" })).toBe("submitted");
  expect(await submit(decision("retry"), { action: "retry" })).toBe("submitted");
  Object.assign(live, { goals: [goal([], "pending_approval")] });
  expect(await submit(decision("plan"), { action: "approve" })).toBe("submitted");
  expect(vi.mocked(live.handleControlGoal!).mock.calls).toEqual([
    ["goal", { action: "approve", task_id: "needs_review" }],
    ["goal", { action: "retry", task_id: "failed" }],
    ["goal", { action: "approve" }],
  ]);
});

it("rejects expired or ambiguous snapshots, changed questions and permission loss while reading", async () => {
  const { submit, live, read, decision } = setup();
  const room = decision("room");
  const answer = decision("answer");
  const expired = { ...approval, status: "expired" as const };
  for (const snapshot of [[], [expired], [approval, expired], [{ ...approval, detail: "Changed" }]]) {
    read.listRoomApprovals.mockResolvedValueOnce(snapshot);
    expect(await submit(room, { action: "deny" })).toBe("changed");
  }
  read.getGoal.mockResolvedValueOnce(goal([{ ...task("needs_input"), question: "New question?" }]));
  expect(await submit(answer, { action: "answer", text: "Yes" })).toBe("changed");
  const pending = submit(answer, { action: "answer", text: "Yes" });
  live.online = false;
  expect(await pending).toBe("changed");
  expect(live.handleResolveApproval).not.toHaveBeenCalled();
  expect(live.handleControlGoal).not.toHaveBeenCalled();
});

it("does not claim success or submit again after an inconsistent approval receipt", async () => {
  const { submit, live, decision } = setup();
  const row = decision("room");
  vi.mocked(live.handleResolveApproval!).mockResolvedValueOnce({ ...approval, room_id: "another", status: "denied" });
  expect(await submit(row, { action: "deny" })).toBe("unconfirmed");
  expect(await submit(row, { action: "approve" })).toBe("changed");
  expect(live.handleResolveApproval).toHaveBeenCalledTimes(1);
});

it("requires a known approval kind and surfaces changed approval scope", async () => {
  const { live, submit, decision } = setup();
  const unknown = { ...live, approvals: [{ ...approval, kind: "unsupported" as never }] };
  expect(decisionFor(unknown, selectInbox(unknown).find(item => item.source === "approval")!)).toBeUndefined();
  vi.mocked(live.handleResolveApproval!).mockResolvedValueOnce({ ...approval, status: "approved", scope: "session" });
  expect(await submit(decision("room"), { action: "approve" })).toBe("unconfirmed");
});

it("shows the plan and rechecks the actual task instructions even when timestamps coincide", async () => {
  const { live, decision, submit, read } = setup();
  const review = { ...task("needs_review"), instruction: "Inspect changes", summary: "Ready" };
  const plan = goal([{ ...review, status: "pending" }], "pending_approval");
  Object.assign(live, { goals: [plan] });
  expect(decision("plan").detail).toContain("Inspect changes");
  Object.assign(live, { goals: [goal([review])] });
  read.getGoal.mockResolvedValueOnce(goal([{ ...review, instruction: "Different task" }]));
  expect(await submit(decision("review"), { action: "approve" })).toBe("changed");
  expect(live.handleControlGoal).not.toHaveBeenCalled();
});

it("suppresses a replay of the same approved ID but permits a new task attempt", async () => {
  const { live, submit, decision, read } = setup();
  expect(await submit(decision("room"), { action: "approve" })).toBe("submitted");
  const renamed = { ...approval, title: "Checks" };
  Object.assign(live, { approvals: [renamed] });
  read.listRoomApprovals.mockResolvedValueOnce([renamed]);
  expect(await submit(decision("room"), { action: "deny" })).toBe("changed");
  expect(live.handleResolveApproval).toHaveBeenCalledTimes(1);
  expect(await submit(decision("retry"), { action: "retry" })).toBe("submitted");
  Object.assign(live, { goals: [goal([{ ...task("failed"), attempt: 2 }])] });
  expect(await submit(decision("retry"), { action: "retry" })).toBe("submitted");
  expect(live.handleControlGoal).toHaveBeenCalledTimes(2);
});

it("times out only the preflight read, releases its lock and ignores a late snapshot", async () => {
  vi.useFakeTimers();
  try {
    const { live, read, decision, submit } = setup();
    let release!: (result: typeof approval[]) => void;
    read.listRoomApprovals.mockReturnValueOnce(new Promise(resolve => { release = resolve; }));
    const action = submit(decision("room"), { action: "deny" });
    const completed = vi.fn();
    void action.then(completed);
    await vi.advanceTimersByTimeAsync(30_001);
    expect(completed).toHaveBeenCalledWith("failed");
    expect(await submit(decision("room"), { action: "approve" })).toBe("submitted");
    release([approval]);
    await vi.runAllTimersAsync();
    expect(live.handleResolveApproval).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});
