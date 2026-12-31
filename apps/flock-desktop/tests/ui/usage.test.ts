import { expect, it } from "vitest";
import type { ChatMessage, RoomTokenUsageSummary, TokenUsage } from "../../src/types";
import { adaptUsage, summarizeUsage } from "../../src/features/usage";

function usage(total: number, estimated = false): TokenUsage {
  return {
    total_tokens: total, input_tokens: 0, output_tokens: total,
    cache_read_tokens: 0, cache_write_tokens: 0, estimated,
  };
}

function message(id: string, total: number, overrides: Partial<ChatMessage> = {}): ChatMessage {
  return {
    id, room_id: "room", from_peer: "alice", created_at: Date.UTC(2026, 11, 30),
    content: "", hop_count: 0, attachments: [], token_usage: usage(total), ...overrides,
  };
}

it("separates measured, estimated and missing usage, respecting provider totals and cache-only counts", () => {
  const rows = adaptUsage({ messages: [
    message("a", 12, { token_usage: { ...usage(12), cache_read_tokens: 10 } }),
    message("b", 0, { token_usage: { ...usage(0, true), cache_write_tokens: 5 } }),
    message("c", 0, { token_usage: null }),
    message("d", 0),
    message("e", -4),
  ] });
  expect(summarizeUsage(rows).total).toMatchObject({
    tokens: 17, measured: 12, estimated: 5, unknown: 3,
  });
});

it("deduplicates by room and message, preferring measured data over an earlier estimate", () => {
  const first = message("a", 0, { token_usage: usage(7, true) });
  const measured = message("a", 11);
  const other = message("a", 3, { room_id: "other" });
  for (const messages of [[first, measured, measured, other], [other, measured, first]]) {
    const rows = adaptUsage({ messages });
    expect(rows).toHaveLength(2);
    expect(summarizeUsage(rows).total.tokens).toBe(14);
  }
});

it("groups exact repository roots and agents, leaving ambiguous worktrees unassigned", () => {
  const rows = adaptUsage({
    rooms: [{ id: "room", worktree_id: "tree" }],
    worktrees: [
      { id: "tree", repo_root: "/a/demo" },
      { id: "second", repo_root: "/b/demo", room_id: "other" },
      { id: "one", repo_root: "/a/demo", room_id: "ambiguous" },
      { id: "two", repo_root: "/b/demo", room_id: "ambiguous" },
    ],
    messages: [
      message("a", 7), message("b", 2, { from_peer: "bob" }),
      message("c", 4, { room_id: "other" }), message("d", 3, { room_id: "ambiguous" }),
    ],
  });
  const projects = summarizeUsage(rows, { agent: "alice", groupBy: "project" });
  expect(projects.groups.map(g => [g.key, g.tokens])).toEqual([["/a/demo", 7], ["/b/demo", 4], [null, 3]]);
  const agents = summarizeUsage(rows, { project: "/a/demo", groupBy: "agent" });
  expect(agents.groups.map(g => [g.key, g.tokens])).toEqual([["alice", 7], ["bob", 2]]);
  expect(summarizeUsage(rows, { project: null }).total.tokens).toBe(3);
});

it("uses inclusive UTC days for Unix seconds and milliseconds and rejects invalid intervals", () => {
  const start = Date.UTC(2024, 1, 29);
  const rows = adaptUsage({ messages: [
    message("a", 1, { created_at: start - 1 }),
    message("b", 2, { created_at: start / 1000 }),
    message("c", 4, { created_at: start + 86_399_999 }),
    message("d", 8, { created_at: start + 86_400_000 }),
    message("e", 16, { created_at: 0 }),
    message("f", 32, { created_at: Infinity }),
  ] });
  const range = { from: "2024-02-29", to: "2024-02-29" };
  const report = summarizeUsage(rows, { ...range, groupBy: "day" });
  expect(report.groups).toMatchObject([{ key: "2024-02-29", tokens: 6 }]);
  expect(summarizeUsage(rows, { day: null }).total.tokens).toBe(48);
  for (const from of ["2024-02-30", "2024-03-01"]) {
    expect(summarizeUsage(rows, { ...range, from })).toMatchObject({ invalidRange: true, groups: [] });
  }
});

function summary(overrides: Partial<RoomTokenUsageSummary> = {}): RoomTokenUsageSummary {
  return {
    room_id: "room", message_count: 3, estimated_count: 1, ...usage(30),
    by_peer: { alice: usage(20, true), bob: usage(10) }, ...overrides,
  };
}

it("uses each room snapshot once and preserves peer totals without marking a mixed peer as estimated", () => {
  const rows = adaptUsage({
    worktrees: [{ id: "tree", room_id: "room", repo_root: "/p" }],
    summaries: [summary(), summary()],
  });
  const report = summarizeUsage(rows, { groupBy: "agent", project: "/p" });
  expect(report.total).toMatchObject({ tokens: 30, measured: 10, mixed: 20, estimated: 0 });
  expect(report.groups).toMatchObject([{ key: "alice", tokens: 20 }, { key: "bob", tokens: 10 }]);
  expect(summarizeUsage(rows, { from: "2026-12-01" }).total.tokens).toBeNull();
  const estimated = adaptUsage({ summaries: [summary({ by_peer: {}, estimated_count: 3 })] });
  expect(summarizeUsage(estimated).total.estimated).toBe(30);
});

it("subtracts loaded usage from room snapshots before filtering a partial message page", () => {
  const messages = [message("a", 8), message("missing", 0)];
  const rows = adaptUsage({ summaries: [summary()], messages });
  expect(summarizeUsage(rows).total).toMatchObject({ tokens: 30, measured: 18, mixed: 12, unknown: 1 });
  expect(summarizeUsage(rows, { day: null, agent: "alice" }).total.tokens).toBe(12);
  expect(summarizeUsage(rows, { from: "2026-12-30" }).total.tokens).toBe(8);
  const loaded = adaptUsage({
    messages: [...messages, message("b", 12, { token_usage: usage(12, true) })],
    summaries: [summary()],
  });
  expect(summarizeUsage(loaded).total).toMatchObject({ tokens: 30, measured: 18, estimated: 12, mixed: 0 });
  const stale = adaptUsage({ messages: [message("a", 36)], summaries: [summary()] });
  expect(summarizeUsage(stale).total.tokens).toBe(36);
});

it("deduplicates billing receipts and keeps reported and estimated micros separate by currency", () => {
  const receipt = {
    room_id: "room", message_id: "a", receipt_id: "first", model: "small",
    cost: { currency: "USD", micros: 7, estimated: false },
  };
  const rows = adaptUsage({
    messages: [message("a", 3), message("b", 5), message("c", 7), message("d", 8), message("e", 4)],
    receipts: [
      receipt, receipt,
      { ...receipt, message_id: "b", receipt_id: "next", cost: { ...receipt.cost, estimated: true } },
      { ...receipt, message_id: "c", receipt_id: "third", model: "large",
        cost: { currency: "EUR", micros: 13, estimated: false } },
      { ...receipt, message_id: "d", receipt_id: "invalid", cost: { ...receipt.cost, micros: -1 } },
      { ...receipt, message_id: "orphan", receipt_id: "orphan" },
    ],
  });
  const report = summarizeUsage(rows, { groupBy: "model" });
  expect(report.total).toMatchObject({
    tokens: 27, unpriced: 2,
    costs: [
      { currency: "EUR", measured: 13n, estimated: null },
      { currency: "USD", measured: 7n, estimated: 7n },
    ],
  });
  expect(summarizeUsage(rows, { model: "small" }).total.tokens).toBe(16);
  expect(summarizeUsage(rows, { model: null }).total.costs).toEqual([]);
});

it("withholds conflicting charges and keeps an explicit zero distinct from missing prices", () => {
  const receipt = {
    room_id: "room", message_id: "a", receipt_id: "same",
    cost: { currency: "USD", micros: 20, estimated: false },
  };
  const receipts = [
    receipt, { ...receipt, message_id: "b" },
    { ...receipt, message_id: "c", receipt_id: "zero", cost: { ...receipt.cost, micros: 0 } },
    { ...receipt, message_id: "c", receipt_id: "estimate", cost: { ...receipt.cost, estimated: true } },
    { ...receipt, message_id: "d", receipt_id: "one" },
    { ...receipt, message_id: "d", receipt_id: "two", cost: { ...receipt.cost, micros: 10 } },
  ];
  const messages = ["a", "b", "c", "d"].map(id => message(id, 1));
  for (const batch of [receipts, [...receipts].reverse()]) {
    const { total } = summarizeUsage(adaptUsage({ messages, receipts: batch }));
    expect(total).toMatchObject({
      tokens: 4, unpriced: 3, costs: [{ currency: "USD", measured: 0n, estimated: null }],
    });
  }
});

it("ties a model only to a matching delivered request and prioritizes explicit model evidence", () => {
  const delivery = {
    id: "delivery", room_id: "room", message_id: "request", target_peer: "alice", target_session: "session",
    status: "delivered" as const, model: "requested",
  };
  const reply = { reply_to: "request", from_session: "session" };
  const rows = adaptUsage({
    messages: [
      message("request", 2), message("a", 5, reply), message("b", 10, reply),
      message("wrong-session", 3, { ...reply, from_session: "other" }),
      message("other-peer", 1, { ...reply, from_peer: "bob" }),
    ],
    deliveries: [delivery, delivery, { ...delivery, room_id: "other", model: "elsewhere" },
      { ...delivery, status: "failed", model: "failed" }],
    receipts: [{ room_id: "room", message_id: "b", receipt_id: "reported", model: "actual" }],
  });
  const report = summarizeUsage(rows, { groupBy: "model" });
  expect(report.groups.map(g => [g.key, g.tokens])).toEqual([[null, 6], ["requested", 5], ["actual", 10]]);
  expect(summarizeUsage(rows, { model: "requested" }).total.requestedModel).toBe(1);
});

it("counts a completed task once only on a reply by its assigned worker in the goal room", () => {
  const task = {
    goal_id: "plan", id: "task", key: "build", status: "done" as const,
    assignee_peer: "alice", worker_session_id: "session", dispatch_message_id: "dispatch",
  };
  const reply = { reply_to: "dispatch", from_session: "session" };
  const rows = adaptUsage({
    messages: [
      message("a", 3, reply), message("b", 5, reply),
      message("c", 2, { ...reply, from_peer: "bob" }),
      message("d", 8, { ...reply, room_id: "other" }),
    ],
    goals: [{ goal: { id: "plan", room_id: "room" }, tasks: [
      task, { ...task, id: "open", status: "running" }, { ...task, id: "wrong", goal_id: "another" },
      { ...task, id: "other-session", worker_session_id: "previous" },
    ] }],
  });
  expect(summarizeUsage(rows).total.tasks).toEqual([{ goalId: "plan", id: "task", key: "build" }]);
  expect(summarizeUsage(rows, { agent: "bob" }).total.tasks).toEqual([]);
  expect(summarizeUsage(rows.filter(row => row.tokens === 8)).total.tasks).toEqual([]);
});

it("requires a merged PR with a matching repository and counts it once across messages", () => {
  const pr = { repo_root: "/project", number: 42, merged_at: Date.UTC(2026, 11, 30, 1) };
  const rows = adaptUsage({
    messages: [message("a", 3), message("b", 2)],
    worktrees: [{ id: "tree", room_id: "room", repo_root: "/project" }],
    receipts: [
      { room_id: "room", message_id: "a", receipt_id: "one", pullRequests: [
        pr, { ...pr, repo_root: "/other", number: 5 }, { ...pr, merged_at: null, number: 8 },
      ] },
      { room_id: "room", message_id: "b", receipt_id: "two", pullRequests: [pr] },
    ],
  });
  expect(summarizeUsage(rows).total.pullRequests).toEqual([pr]);
});

it("does not choose an arbitrary measured value when copies of a message conflict", () => {
  const a = message("a", 7);
  const b = message("a", 12);
  for (const messages of [[a, b, a], [b, a]]) {
    expect(summarizeUsage(adaptUsage({ messages })).total).toMatchObject({ tokens: null, unknown: 1 });
  }
});

it("accepts worktree status records returned by listWorktrees without path-based guessing", () => {
  const rows = adaptUsage({
    rooms: [{ id: "room", worktree_id: "tree" }],
    worktrees: [{ record: { id: "tree", repo_root: "/source" } }],
    summaries: [summary()],
  });
  expect(summarizeUsage(rows, { project: "/source" }).total.tokens).toBe(30);
});
