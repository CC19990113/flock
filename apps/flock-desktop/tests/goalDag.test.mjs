// From apps/flock-desktop with Node 22.18+:
// node --test tests/goalDag.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { createGoalActions, createGoalSync } from "../src/goalSync.ts";
import {
  buildGoalDag, dagBlocker, dagBlockers, dagCenter, dagStatus, dagViewport, findDagMatches, nextDagNode,
  NODE_HEIGHT, NODE_WIDTH, resolveGoalDetail, summarizeDag, traceDag,
} from "../src/goalDag.ts";

function task(key, blocked_by = [], status = "pending") {
  return { id: "id:" + key, key, title: key, blocked_by, status };
}

function assertLayout(graph) {
  const { nodes, order, width, height, edges } = graph;
  assert.deepEqual([...order].sort((a, b) => a - b), nodes.map((_, i) => i));
  assert.equal(new Set(nodes.map((n) => n.id)).size, nodes.length);
  for (const [i, a] of nodes.entries()) {
    assert.ok(a.x >= 0 && a.x + NODE_WIDTH <= width && a.y >= 0 && a.y + NODE_HEIGHT <= height);
    for (const b of nodes.slice(i + 1)) {
      assert.ok(Math.abs(a.x - b.x) >= NODE_WIDTH || Math.abs(a.y - b.y) >= NODE_HEIGHT);
    }
  }
  for (const { from, to, path } of edges) {
    assert.ok(nodes[from].x + NODE_WIDTH < nodes[to].x);
    assert.ok(nodes[from].children.includes(to));
    assert.ok(nodes[to].parents.includes(from));
    assert.doesNotMatch(path, /NaN|Infinity|undefined/);
  }
}

test("empty and single-task goals", () => {
  assertLayout(buildGoalDag([]));
  const single = buildGoalDag([task("only")]);
  assertLayout(single);
  assert.equal(single.edges.length, 0);
  assert.deepEqual(traceDag(single.nodes, 0), { upstream: new Set(), downstream: new Set() });
});

test("a notification selection survives empty and partial snapshots until its goal arrives", () => {
  const other = { goal: { id: "other" } };
  const target = { goal: { id: "target" } };
  const selected = (goals, filtered = goals) => resolveGoalDetail(goals, filtered, target.goal.id);
  assert.equal(selected([]), null);
  assert.equal(selected([other]), null);
  assert.equal(selected([other, target], [other]), target);
});

test("without an explicit selection the first filtered goal takes precedence", () => {
  const first = { goal: { id: "first" } };
  const second = { goal: { id: "second" } };
  assert.equal(resolveGoalDetail([first, second], [second], ""), second);
  assert.equal(resolveGoalDetail([first, second], [], ""), first);
  assert.equal(resolveGoalDetail([], [], ""), null);
});

test("search matches normalized keys, titles and assignees in graph order without dropping edges", () => {
  const graph = buildGoalDag([
    { ...task("release", ["api"]), title: "发布验收", assignee_peer: "Editor" },
    { ...task("api"), title: "Build API", assignee_peer: "Editor" },
    { ...task("other"), title: null, assignee_peer: null }, null,
  ]);
  const before = structuredClone(graph);
  assert.deepEqual(findDagMatches(graph, "  EdItOr "), [1, 0]);
  assert.deepEqual(findDagMatches(graph, "aPi"), [1]);
  assert.deepEqual(findDagMatches(graph, "发布"), [0]);
  assert.deepEqual(findDagMatches(graph, "  "), []);
  assert.deepEqual(findDagMatches(graph, "none"), []);
  assert.deepEqual(graph, before);
});

test("search wraps by stable selection and restarts after a selected match disappears", () => {
  const tasks = [task("job-c", ["job-b"]), task("job-b", ["job-a"]), task("job-a"), task("else")];
  const first = buildGoalDag(tasks);
  const next = (graph, id, query = "job") => nextDagNode(graph.nodes, findDagMatches(graph, query), id);
  const start = next(first, null);
  assert.equal(start.key, "job-a");
  const updated = buildGoalDag([...tasks].reverse());
  const second = next(updated, start.id);
  assert.equal(second.key, "job-b");
  assert.equal(next(first, next(first, second.id).id).id, start.id);
  assert.equal(next(buildGoalDag(tasks.slice(1)), first.nodes[0].id).id, start.id);
  assert.equal(next(updated, second.id, "else").key, "else");
  assert.equal(next(updated, second.id, "missing"), null);
});

test("multi-root join, fork, second join, shortcut and independent task", () => {
  const tasks = [
    task("ship", ["ui", "api", "start"]), task("ui", ["spec"]), task("api", ["spec"]),
    task("spec", ["start", "audit"]), task("audit"), task("start"), task("aside"),
  ];
  const graph = buildGoalDag(tasks);
  assertLayout(graph);
  assert.deepEqual(graph.nodes.map((n) => n.rank), [3, 2, 2, 1, 0, 0, 0]);
  assert.equal(graph.edges.length, 7);
  const bypass = graph.edges.find((e) => e.from === 5 && e.to === 0);
  const lane = Number(bypass.path.match(/ ([\d.]+) H/)[1]);
  assert.ok(lane > 0 && graph.nodes.every((n) => lane < n.y));
  const { upstream, downstream } = traceDag(graph.nodes, 1);
  assert.deepEqual(upstream, new Set([3, 4, 5]));
  assert.deepEqual(downstream, new Set([0]));
  // No route through a sibling branch or the isolated task.
  assert.deepEqual(graph.nodes[1].parents, [3]);
  assert.deepEqual(graph.nodes[1].children, [0]);

  const shuffled = buildGoalDag(tasks.reverse().map((t) => ({
    ...t, blocked_by: [...t.blocked_by].reverse(), status: "done",
  })));
  const positions = (g) => g.order.map((i) => [g.nodes[i].key, g.nodes[i].x, g.nodes[i].y]);
  assert.deepEqual(positions(shuffled), positions(graph));
  assert.deepEqual(shuffled.edges.map((e) => e.path), graph.edges.map((e) => e.path));
});

test("key normalization, repeated edges, unresolved keys and malformed payloads", () => {
  const input = [
    task(" a "), task("b", ["a", " a", "", "gone", "gone"]), task("a2"), task("a2"),
    task("c", ["a2"]), { ...task("d"), blocked_by: null }, task("", [42]), null,
    task("constructor", [], "__proto__"),
  ];
  const original = structuredClone(input);
  const graph = buildGoalDag(input);
  assert.deepEqual(input, original);
  assertLayout(graph);
  const { nodes, edges } = graph;
  assert.equal(nodes.length, input.length);
  assert.deepEqual(edges.map((e) => [e.from, e.to]), [[0, 1]]);
  assert.deepEqual(nodes[1].task.blocked_by, ["a", "gone"]);
  assert.ok(nodes[1].issues.has("duplicateDependency"));
  assert.deepEqual(nodes[1].unresolved, ["gone"]);
  assert.ok(nodes[2].issues.has("duplicateKey") && nodes[3].issues.has("duplicateKey"));
  assert.deepEqual(nodes[4].unresolved, ["a2"]);
  assert.equal(dagStatus(nodes[4], nodes), "blocked");
  for (const i of [5, 6, 7]) assert.ok(nodes[i].issues.has("invalid"));
  assert.equal(dagStatus(nodes[8], nodes), "unknown");
});

test("pending roots with duplicate keys are blocked and never counted as schedulable", () => {
  const graph = buildGoalDag([task("job"), task(" job "), task("ready")]);
  for (const i of [0, 1]) {
    assert.equal(dagStatus(graph.nodes[i], graph.nodes, "active"), "blocked");
    assert.deepEqual(dagBlocker(i, graph.nodes), { reason: "invalid", nodes: [] });
  }
  assert.deepEqual(summarizeDag(graph, "active").groups.pending, [2]);
});

test("shortcuts sharing a source use separate lanes above the task cards", () => {
  const graph = buildGoalDag([
    task("a"), task("b", ["a"]), task("c", ["a", "b"]), task("d", ["a", "c"]),
  ]);
  const { nodes, edges } = graph;
  const lanes = edges.filter((e) => e.from === 0 && e.to > 1)
    .map((e) => Number(e.path.match(/ ([\d.]+) H/)[1]));
  assert.equal(new Set(lanes).size, 2);
  assert.ok(Math.max(...lanes) < nodes[1].y);
  assert.deepEqual(nodes[0].children, [3, 2, 1]);
  assert.deepEqual(nodes[3].parents, [0, 2]);
});

test("only edges internal to a cycle are suppressed, including self-loops", () => {
  const graph = buildGoalDag([
    task("out", ["b"]), task("a", ["in", "c"]), task("b", ["a"]),
    task("c", ["b"]), task("in"), task("self", ["self"]),
  ]);
  assertLayout(graph);
  assert.deepEqual(graph.nodes.map((n) => n.issues.has("cycle")), [false, true, true, true, false, true]);
  assert.deepEqual(graph.nodes.map((n) => n.rank), [2, 1, 1, 1, 0, 0]);
  assert.deepEqual(graph.edges.map((e) => [e.from, e.to]), [[4, 1], [2, 0]]);
  assert.equal(dagStatus(graph.nodes[5], graph.nodes), "blocked");
});

test("pending tasks require every parent done, then resource lock availability", () => {
  for (const status of ["pending", "running", "needs_review", "needs_input", "failed", "cancelled", "done"]) {
    const { nodes } = buildGoalDag([
      task("a", [], status), task("b", [], "done"), task("join", ["a", "b"]),
      { ...task("locked", ["a"]), blocked_by_lock_holder: "other:task" },
      task("cancel", ["a"], "cancelled"),
    ]);
    assert.equal(dagStatus(nodes[0], nodes), status);
    assert.equal(dagStatus(nodes[2], nodes), status === "done" ? "pending" : "blocked");
    assert.equal(dagStatus(nodes[3], nodes), status === "done" ? "locked" : "blocked");
    assert.equal(dagStatus(nodes[4], nodes), "cancelled");
  }
});

test("blocked tasks expose the actionable upstream cause and goal execution gate", () => {
  const graph = buildGoalDag([
    task("failed"), task("cancelled"), task("wait-failed", ["failed"]),
    task("wait-cancelled", ["cancelled"]), task("ready"),
    { ...task("locked"), blocked_by_lock_holder: "other-goal:other-task" },
  ]);
  graph.nodes[0].task.status = "failed";
  graph.nodes[1].task.status = "cancelled";
  assert.deepEqual(dagBlocker(2, graph.nodes), { reason: "failed", nodes: [0] });
  assert.deepEqual(dagBlocker(3, graph.nodes), { reason: "cancelled", nodes: [1] });
  assert.deepEqual(dagBlocker(5, graph.nodes), {
    reason: "locked", nodes: [], lockHolder: "other-goal:other-task",
  });
  assert.equal(dagStatus(graph.nodes[4], graph.nodes, "paused"), "paused");
  assert.equal(dagStatus(graph.nodes[4], graph.nodes, "pending_approval"), "approval");
  assert.deepEqual(summarizeDag(graph, "paused").groups.paused, [4]);
  for (const status of ["active", "needs_attention"]) {
    assert.equal(dagStatus(graph.nodes[4], graph.nodes, status), "pending");
  }
  for (const status of ["completed", "cancelled", "failed", "unexpected"]) {
    assert.equal(dagStatus(graph.nodes[4], graph.nodes, status), "unknown");
  }
});

test("transitive failure explanation and direct status agree for a 256-node stress snapshot", () => {
  const tasks = Array.from({ length: 256 }, (_, i) => task(`job-${i}`,
    Array.from({ length: Math.min(4, i) }, (_, j) => `job-${i - j - 1}`), i ? "pending" : "failed"));
  const graph = buildGoalDag(tasks);
  assertLayout(graph);
  assert.equal(graph.edges.length, 1014);
  assert.deepEqual(dagBlocker(255, graph.nodes), { reason: "failed", nodes: [0] });
  assert.equal(summarizeDag(graph).groups.blocked.length, 255);
  assert.deepEqual(findDagMatches(graph, "job-20"), [20, 200, 201, 202, 203, 204, 205, 206, 207, 208, 209]);
});

test("64-task chain, fan-out and dense DAG retain every dependency", () => {
  const keys = Array.from({ length: 64 }, (_, i) => String(i));
  const chain = buildGoalDag(keys.map((key, i) => task(key, i ? [keys[i - 1]] : [])).reverse());
  assertLayout(chain);
  assert.equal(chain.nodes[0].rank, 63);
  assert.equal(traceDag(chain.nodes, 0).upstream.size, 63);
  const fan = buildGoalDag(keys.map((key, i) => task(key, i ? ["0"] : [])));
  assertLayout(fan);
  assert.equal(fan.edges.length, 63);
  const dense = buildGoalDag(keys.map((key, i) => task(key, keys.slice(0, i))));
  assertLayout(dense);
  assert.equal(dense.edges.length, 2016);
  assert.ok(dense.height < 260);
});

test("summary counts each task once and cycles in graph order within each status", () => {
  const tasks = [
    task("z", ["a"]), task("pending", ["ready"]), task("a", [], "running"),
    task("input", [], "needs_input"), task("review", [], "needs_review"),
    task("bad", [], "failed"), task("ready", [], "done"), task("stop", [], "cancelled"),
    { ...task("busy", ["ready"]), blocked_by_lock_holder: "other:task" },
    task("future", [], "not_yet_supported"), task("b", ["a"]),
  ];
  const graph = buildGoalDag(tasks);
  const { groups, statuses, visible } = summarizeDag(graph);
  assert.equal(visible.length, 10);
  assert.deepEqual(statuses, [
    "blocked", "pending", "running", "needs_input", "needs_review", "failed", "done",
    "cancelled", "locked", "unknown", "blocked",
  ]);
  assert.deepEqual(groups.blocked, graph.order.filter((i) => i === 0 || i === 10));
  assert.deepEqual(visible.flatMap((status) => groups[status]).sort((a, b) => a - b), tasks.map((_, i) => i));
  tasks[2].status = "done";
  const updated = summarizeDag(buildGoalDag(tasks));
  assert.equal(updated.groups.pending.length, 3);
  assert.equal(updated.groups.done.length, 2);
  assert.equal(updated.visible.includes("blocked"), false);
  assert.deepEqual(summarizeDag(buildGoalDag([])).visible, []);
});

test("overview tracks visible fractions, scrollbar gutters, resize and overscroll", () => {
  const page = {
    clientWidth: 400, clientHeight: 300, scrollWidth: 800, scrollHeight: 1200,
    scrollLeft: 100, scrollTop: 600,
  };
  assert.deepEqual(dagViewport(page), { x: 0.125, y: 0.5, width: 0.5, height: 0.25 });
  assert.deepEqual(dagViewport({ ...page, scrollLeft: -15, scrollTop: 990 }),
    { x: 0, y: 0.75, width: 0.5, height: 0.25 });
  assert.deepEqual(dagViewport({ ...page, clientWidth: 800 }),
    { x: 0, y: 0.5, width: 1, height: 0.25 });
  assert.deepEqual(dagViewport({ ...page, clientWidth: 384, scrollHeight: 300 }),
    { x: 0.125, y: 0, width: 0.48, height: 1 });
  assert.equal(dagViewport({ ...page, scrollWidth: 400, scrollHeight: 300 }), null);
  assert.equal(dagViewport({ ...page, clientWidth: 0 }), null);
});

test("focus view retains a clamped center and follows deliberate pans at manual zoom", () => {
  const anchor = dagCenter(150, 300, 800, 1.5, 0);
  assert.equal(anchor, 200);
  assert.equal(dagCenter(0, 1500, 800, 1.5, anchor), anchor);
  assert.equal(dagCenter(0, 900, 800, 1.5, anchor), anchor);
  assert.equal(dagCenter(300, 900, 800, 1.5, 740), 740);
  assert.equal(dagCenter(240, 900, 800, 1.5, anchor), 460);
  assert.equal(dagCenter(150.4, 300, 800, 1.5, anchor), anchor);
});

function detail(id, status, taskStatus, time, events = []) {
  return {
    goal: { id, status, updated_at: time },
    tasks: [{ ...task(id, [], taskStatus), goal_id: id, updated_at: time, attempt: 1, retry_count: 0 }],
    recent_events: events.map(key => ({ id: key, goal_id: id, created_at: time })),
  };
}

test("late controls and snapshots cannot reverse a newer WS transition in the same millisecond", () => {
  const sync = createGoalSync();
  const active = detail("a", "active", "running", 50, ["start"]);
  const paused = detail("a", "paused", "pending", 50, ["pause", "start"]);
  const resumed = detail("a", "active", "running", 50, ["again", "resume", "pause", "start"]);
  resumed.tasks[0].attempt = 2;
  sync.snapshot([active]);
  assert.deepEqual(sync.upsert(paused), [paused]);
  assert.deepEqual(sync.upsert(resumed), [resumed]);
  assert.equal(sync.upsert(paused), undefined);
  assert.equal(sync.upsert(structuredClone(resumed)), undefined);
  assert.deepEqual(sync.snapshot([active]), [resumed]);
});

test("task-only updates beat old polls and equal-time polls refresh cross-goal lock annotations", () => {
  const sync = createGoalSync();
  const old = detail("one", "active", "pending", 1);
  const running = structuredClone(old);
  Object.assign(running.tasks[0], { status: "running", updated_at: 3 });
  const waiting = detail("two", "active", "pending", 1);
  waiting.tasks[0].blocked_by_lock_holder = "one:id:one";
  sync.snapshot([running, waiting]);
  assert.equal(sync.upsert(old), undefined);
  const free = detail("two", "active", "pending", 1);
  assert.deepEqual(sync.snapshot([old, free]), [running, free]);
});

test("terminal goals resist stale pushes, failed goals may retry, and deletion survives late replies", () => {
  const sync = createGoalSync();
  const done = detail("a", "completed", "done", 3);
  const failed = detail("b", "failed", "failed", 4);
  const retry = detail("b", "active", "pending", 5);
  retry.tasks[0].retry_count++;
  sync.snapshot([done, failed]);
  assert.equal(sync.upsert(detail("a", "active", "pending", 4)), undefined);
  assert.deepEqual(sync.upsert(retry), [done, retry]);
  assert.deepEqual(sync.remove("a"), [retry]);
  assert.equal(sync.upsert(done), undefined);
  assert.deepEqual(sync.snapshot([done, retry]), [retry]);
  assert.deepEqual(sync.snapshot([]), []);
});

test("duplicate and stale attention is suppressed without swallowing a fresh question or host approval", () => {
  const sync = createGoalSync();
  const asking = detail("a", "needs_attention", "needs_input", 1);
  const event = { goal_id: "a", task_id: "id:a", kind: "needs_input", message: "continue?" };
  sync.upsert(asking);
  assert.equal(sync.acceptAttention(event), true);
  assert.equal(sync.acceptAttention(event), false);
  sync.upsert(detail("a", "active", "running", 2));
  assert.equal(sync.acceptAttention(event), false);
  assert.equal(sync.acceptAttention({ ...event, kind: "needs_review" }), true);
  const again = detail("a", "needs_attention", "needs_input", 3);
  again.tasks[0].attempt++;
  sync.upsert(again);
  assert.equal(sync.acceptAttention(event), true);
  sync.remove("a");
  assert.equal(sync.acceptAttention(event), false);
});

test("duplicate actions share the goal guard, unrelated writes finish independently, failures unblock retry", async () => {
  const changes = [];
  const write = createGoalActions(ids => changes.push([...ids]));
  const { promise, resolve } = Promise.withResolvers();
  const first = write("a", () => promise);
  await write("a", async () => assert.fail("duplicate request"));
  await assert.rejects(write("b", async () => { throw new Error("offline"); }), /offline/);
  assert.deepEqual(changes, [["a"], ["a", "b"], ["a"]]);
  await write("b", async () => {});
  assert.deepEqual(changes.at(-1), ["a"]);
  resolve();
  await first;
  assert.deepEqual(changes.at(-1), []);
});

test("bounded deletion history isolates new goals and protects the current attempt under churn", () => {
  const sync = createGoalSync();
  const ongoing = detail("online", "active", "running", 5);
  const removed = detail("removed", "cancelled", "cancelled", 6);
  const replacement = detail("replacement", "active", "running", 6);
  removed.goal.title = replacement.goal.title = "build";
  sync.snapshot([ongoing, removed]);
  for (let i = 0; i < 1024; i++) sync.remove("old-" + i);
  sync.remove(removed.goal.id);
  assert.equal(sync.upsert(removed), undefined);
  assert.deepEqual(sync.upsert(replacement), [replacement, ongoing]);
  const next = structuredClone(replacement);
  next.tasks[0].attempt++;
  assert.deepEqual(sync.upsert(next), [next, ongoing]);
  assert.equal(sync.upsert(replacement), undefined);
  assert.deepEqual(sync.snapshot([removed, replacement, ongoing]), [next, ongoing]);
  // Forgotten IDs can be loaded again, but recent deletions still block late traffic.
  assert.ok(sync.upsert(detail("old-0", "active", "running", 7)));
  assert.equal(sync.acceptAttention({ goal_id: removed.goal.id, kind: "completed" }), false);
});

test("reordered retries resist stale polls and pushes even when another task was updated", () => {
  const sync = createGoalSync();
  const live = detail("a", "active", "running", 10);
  live.tasks[0].attempt = 2;
  live.tasks[0].retry_count = 1;
  live.tasks.push({ ...live.tasks[0], id: "b", key: "b" });
  sync.snapshot([live]);
  const older = structuredClone(live);
  Object.assign(older.tasks[0], { attempt: 1, retry_count: 0, status: "failed" });
  older.tasks[1].updated_at++;
  older.tasks.reverse();
  assert.equal(sync.upsert(older), undefined);
  assert.deepEqual(sync.snapshot([older]), [live]);
});

test("one task's timestamp cannot mask older goal or task state, ties preserve new questions", () => {
  const sync = createGoalSync();
  const live = detail("g", "needs_attention", "needs_input", 10);
  live.tasks[0].question = "first";
  live.tasks.push({ ...live.tasks[0], id: "other", updated_at: 20 });
  sync.snapshot([live]);
  const stale = structuredClone(live);
  Object.assign(stale.goal, { status: "active", updated_at: 9 });
  assert.equal(sync.upsert(stale), undefined);
  const oldTask = structuredClone(live);
  Object.assign(oldTask.tasks[0], { status: "running", updated_at: 8 });
  oldTask.tasks[1].updated_at++;
  assert.deepEqual(sync.snapshot([oldTask]), [live]);
  const changed = structuredClone(live);
  changed.tasks[0].question = "second";
  assert.deepEqual(sync.upsert(changed), [changed]);
  const retry = structuredClone(changed);
  retry.tasks[0].retry_count++;
  assert.deepEqual(sync.upsert(retry), [retry]);
});

test("damaged detail cannot replace the last usable goal", () => {
  const sync = createGoalSync();
  const live = detail("a", "active", "running", 10);
  sync.snapshot([live]);
  for (const change of [{ tasks: null }, { tasks: [null] }, { recent_events: null },
    { recent_events: [null] }, { tasks: [{ status: "needs_review" }] }]) {
    const broken = { ...live, ...change };
    assert.equal(sync.upsert(broken), undefined);
    assert.deepEqual(sync.snapshot([broken]), [live]);
  }
});

test("blocker explanations skip completed branches and agree across a dense join", () => {
  const graph = buildGoalDag([
    task("failed", [], "failed"), task("done", ["failed"], "done"),
    task("waiting", [], "running"), task("join", ["done", "waiting"]),
  ]);
  assert.deepEqual(dagBlocker(3, graph.nodes), { reason: "dependency", nodes: [2] });
  const keys = Array.from({ length: 96 }, (_, i) => "k" + i);
  const dense = buildGoalDag(keys.map((key, i) => task(key, keys.slice(0, i), i ? "pending" : "failed")));
  assertLayout(dense);
  assert.equal(dense.edges.length, 4560);
  assert.deepEqual(dagBlockers(graph)[3], dagBlocker(3, graph.nodes));
  assert.deepEqual(dagBlockers(dense)[95], { reason: "failed", nodes: [0] });
});

test("an invalid viewport never produces a non-finite frame or center", () => {
  const box = { clientWidth: 320, clientHeight: 200, scrollWidth: 640, scrollHeight: 800,
    scrollLeft: 0, scrollTop: 0 };
  for (const changes of [{ scrollWidth: 0 }, { clientHeight: -1 }, { scrollLeft: NaN }, { scrollHeight: Infinity }]) {
    assert.equal(dagViewport({ ...box, ...changes }), null);
  }
  assert.equal(dagCenter(50, 300, 900, 0, 42), 42);
});
