import { expect, it, vi } from "vitest";
import type { CreateGoalRequest } from "../../src/types";
import { matchGoal, planIssue } from "../../src/features/github/plan";
import { GitHubWorkflow } from "../../src/features/github/workflow";
import { detail, failed, failure, input, issue, linked, plan, ref, target } from "./githubFixtures";


it("plans one Goal task with a stable repository and issue identity", () => {
  const plan = planIssue(issue, target);
  const request: CreateGoalRequest = plan.request;
  expect(plan.key).toBe("north/maps#17");
  expect(request.workspace_path).toBe(target.workspace);
  expect(request.tasks).toHaveLength(1);
  expect(request.tasks[0]).toMatchObject({ assignee_peer: "worker", title: issue.title });
  expect(request.tasks[0].instruction).toContain(plan.key);
  expect(planIssue({ ...issue, repo: "north/maps", title: "Renamed" }, target).request.tasks[0].key)
    .toBe(request.tasks[0].key);
  expect(planIssue({ ...issue, repo: "north/web" }, target).request.tasks[0].key)
    .not.toBe(request.tasks[0].key);
});

it("rejects malformed Issue targets before producing a task", () => {
  for (const invalid of [
    { repo: "north/../maps" }, { repo: "north/.." }, { number: 0 }, { number: 1.5 }, { title: " " },
  ]) {
    expect(() => planIssue({ ...issue, ...invalid }, target)).toThrow(RangeError);
  }
  expect(() => planIssue(issue, { ...target, assignee: "" })).toThrow(RangeError);
});

it("binds only the exact Goal task in the intended workspace", () => {
  const source = detail();
  expect(matchGoal(plan, source)).toMatchObject({ goalId: "route", taskId: "fix", status: "done" });
  const task = source.tasks[0];
  for (const tasks of [[], [task, task], [{ ...task, goal_id: "another" }],
    [{ ...task, key: "unrelated" }], [{ ...task, workspace_path: "/elsewhere" }]]) {
    expect(matchGoal(plan, { ...source, tasks })).toBeUndefined();
  }
  source.goal.workspace_path = source.goal.canonical_workspace = "/another";
  expect(matchGoal(plan, source)).toBeUndefined();
});

it("denies operations by default and rechecks approval at execution", async () => {
  const createGoal = vi.fn(async () => detail());
  const offline = new GitHubWorkflow(input, { createGoal });
  expect(offline.action?.kind).toBe("plan");
  expect(await offline.run(offline.action!.id)).toBe("denied");
  let approved = true;
  const flow = new GitHubWorkflow(input, { createGoal, authorize: () => approved });
  const id = flow.action!.id;
  expect(flow.availability(id)).toBe("ready");
  approved = false;
  expect(await flow.run(id)).toBe("denied");
  expect(createGoal).not.toHaveBeenCalled();
});

it("dispatches an approved Goal draft once even with concurrent clicks and replay", async () => {
  const createGoal = vi.fn(async () => detail());
  const flow = new GitHubWorkflow(input, { createGoal, authorize: action => action.kind === "plan" });
  const id = flow.action!.id;
  const first = flow.run(id);
  expect(await flow.run(id)).toBe("busy");
  expect(await first).toBe("done");
  expect(await flow.run(id)).toBe("stale");
  expect(flow.getSnapshot().binding?.taskId).toBe("fix");
  expect(createGoal).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    id, repo: plan.repo, issue: 17, request: plan.request,
  }));
});

it.each([undefined, 35])("selects a scoped, single-use PR write for existing PR %s", async pr => {
  const publish = vi.fn(async () => ({ number: pr ?? 21 }));
  const kind = pr ? "update-pr" : "create-pr";
  const source = { ...input, ref: { ...ref, pr }, goal: detail() };
  const denied = new GitHubWorkflow(source, { publish, authorize: action => action.kind === "plan" });
  expect(await denied.run(denied.action!.id)).toBe("denied");
  expect(publish).not.toHaveBeenCalled();

  const flow = new GitHubWorkflow(source, { publish, authorize: action => action.kind === kind });
  const command = flow.action!;
  expect(command).toMatchObject({
    kind, repo: "north/maps", issue: 17, branch: ref.branch, head: ref.head, pr,
    goalId: "route", taskId: "fix", title: issue.title, body: "Closes #17",
  });
  expect(await flow.run(command.id)).toBe("done");
  expect(flow.getSnapshot().ref.pr).toBe(pr ?? 21);
  expect(flow.action).toBeUndefined();
  expect(await flow.run(command.id)).toBe("stale");
  expect(publish).toHaveBeenCalledExactlyOnceWith(command);
});

it("requires the bound task to finish and ignores old or unrelated Goal snapshots", async () => {
  const goal = detail();
  goal.tasks[0].status = "running";
  const publish = vi.fn(async () => ({ number: 21 }));
  const flow = new GitHubWorkflow({ ...input, goal }, { publish, authorize: () => true });
  expect(flow.action).toBeUndefined();

  const finished = detail();
  finished.tasks[0].updated_at = 3;
  expect(flow.syncGoal(finished)).toBe(true);
  const write = flow.action!;
  expect(write.kind).toBe("create-pr");
  expect(flow.syncGoal(goal)).toBe(false);
  const other = detail();
  other.tasks[0].id = "replacement";
  other.tasks[0].updated_at = 4;
  expect(flow.syncGoal(other)).toBe(false);
  expect(flow.action).toEqual(write);
  finished.goal.status = "cancelled";
  finished.goal.updated_at = 4;
  expect(flow.syncGoal(finished)).toBe(true);
  expect(await flow.run(write.id)).toBe("stale");
  expect(publish).not.toHaveBeenCalled();
});

it("fails closed on mismatched links and never replays ambiguous PR writes", async () => {
  const goal = detail();
  goal.tasks[0].key = "other";
  expect(() => new GitHubWorkflow({ ...input, goal })).toThrow(RangeError);
  const source = { ...input, ref: { ...ref, pr: 35 }, goal: detail() };
  for (const reply of [async () => ({ number: 99 }), async () => { throw new Error("port error"); }]) {
    const publish = vi.fn(reply);
    const flow = new GitHubWorkflow(source, { publish, authorize: () => true });
    const id = flow.action!.id;
    expect(await flow.run(id)).toBe("failed");
    expect(flow.getSnapshot()).toMatchObject({ ref: source.ref, problem: "unconfirmed" });
    expect(await flow.run(id)).toBe("stale");
    expect(publish).toHaveBeenCalledTimes(1);
  }
});

it("rejects unsafe refs, invalid PR numbers and revisions without a head", () => {
  for (const invalid of [
    { branch: " " }, { branch: "topic/../bad" }, { branch: "-flag" }, { branch: "bad/name.lock" },
    { branch: "bad\\name" }, { head: "" }, { pr: 0 }, { pr: 2.5 },
  ]) {
    expect(() => new GitHubWorkflow({ ...input, ref: { ...ref, ...invalid } })).toThrow(RangeError);
  }
});

it("accepts only the linked run and ignores duplicates, late progress and stale results", () => {
  const flow = new GitHubWorkflow(linked);
  const current = failed(5);
  for (const mismatch of [{ repo: "south/maps" }, { pr: 45 }, { branch: "main" }, { head: "old" }, { run: 0 }]) {
    expect(flow.ingest({ ...current, ...mismatch })).toBe(false);
  }
  const progress = { ...current, status: "running", eventId: "started" } as const;
  expect(flow.ingest(progress)).toBe(true);
  expect(flow.ingest(current)).toBe(true);
  const snapshot = flow.getSnapshot();
  expect(snapshot.ci).toMatchObject({ status: "failed", run: 5, failure });
  expect(flow.ingest({ ...current, run: 6 })).toBe(false);
  expect(flow.ingest({ ...progress, eventId: "late" })).toBe(false);
  expect(flow.ingest({ ...current, status: "passed", eventId: "conflict" })).toBe(false);
  expect(flow.ingest(failed(4))).toBe(false);
  expect(flow.getSnapshot()).toBe(snapshot);
  expect(flow.ingest({ ...failed(6), status: "passed" })).toBe(true);
  expect(flow.ingest(failed(5))).toBe(false);
  expect(flow.getSnapshot().ci?.status).toBe("passed");
});

it("requires separate repair authorization and waits for the scheduled recheck on its new revision", async () => {
  const repairAndRecheck = vi.fn(async () => ({ head: "revision-2", run: 7 }));
  let approved = false;
  const flow = new GitHubWorkflow(linked, {
    repairAndRecheck, authorize: action => approved && action.kind === "repair",
  });
  flow.ingest(failed(5));
  const repair = flow.action!;
  expect(repair).toMatchObject({ kind: "repair", pr: 35, run: 5, attempt: 1, failure });
  expect(await flow.run(repair.id)).toBe("denied");
  expect(repairAndRecheck).not.toHaveBeenCalled();
  approved = true;
  expect(await flow.run(repair.id)).toBe("done");
  expect(repairAndRecheck).toHaveBeenCalledExactlyOnceWith(repair);
  expect(flow.getSnapshot()).toMatchObject({
    ref: { head: "revision-2" }, attempts: 1, ci: { status: "running", run: 7 },
  });
  expect(flow.action).toBeUndefined();
  expect(await flow.run(repair.id)).toBe("stale");
  expect(flow.ingest(failed(8))).toBe(false);
  expect(flow.ingest(failed(6, "revision-2"))).toBe(false);
  expect(flow.ingest({ ...failed(7, "revision-2"), status: "passed" })).toBe(true);
  expect(flow.getSnapshot().ci?.status).toBe("passed");
});

it("caps repairs across revisions and offers one actionable local todo for 07", async () => {
  const repairAndRecheck = vi.fn(async ({ run }: { run: number }) => ({
    run: run + 1, head: `revision-${run + 1}`,
  }));
  const addTodo = vi.fn(async () => {});
  let handoffAllowed = false;
  const flow = new GitHubWorkflow(linked, {
    repairAndRecheck, addTodo, authorize: action => action.kind === "repair" || handoffAllowed,
  });
  for (const run of [1, 2]) {
    flow.ingest(failed(run, `revision-${run}`));
    expect(flow.action).toMatchObject({ kind: "repair", attempt: run });
    expect(await flow.run(flow.action!.id)).toBe("done");
  }
  flow.ingest(failed(3, "revision-3"));
  const todo = flow.action!;
  expect(todo).toMatchObject({
    kind: "todo", reason: "limit", repo: "north/maps", issue: 17, pr: 35, goalId: "route",
    taskId: "fix", head: "revision-3", run: 3, failure, attempts: 2,
  });
  expect(await flow.run(todo.id)).toBe("denied");
  expect(addTodo).not.toHaveBeenCalled();
  handoffAllowed = true;
  expect(await flow.run(todo.id)).toBe("done");
  expect(flow.getSnapshot().handedOff).toBe(true);
  expect(flow.ingest(failed(4, "revision-3"))).toBe(true);
  expect(flow.action).toBeUndefined();
  expect(await flow.run(todo.id)).toBe("stale");
  expect(repairAndRecheck).toHaveBeenCalledTimes(2);
  expect(addTodo).toHaveBeenCalledExactlyOnceWith(todo);
});

it("routes an unconfirmed repair to review without retrying the same write", async () => {
  const repairAndRecheck = vi.fn(async () => { throw new Error("unconfirmed"); });
  const flow = new GitHubWorkflow(linked, { repairAndRecheck, authorize: () => true });
  flow.ingest(failed(5));
  const id = flow.action!.id;
  expect(await flow.run(id)).toBe("failed");
  expect(await flow.run(id)).toBe("stale");
  expect(flow.action).toMatchObject({ kind: "todo", reason: "unconfirmed", run: 5, attempts: 1 });
  expect(await flow.run(flow.action!.id)).toBe("offline");
  expect(repairAndRecheck).toHaveBeenCalledTimes(1);
});

it("keeps a terminal recheck that arrived before the repair receipt", async () => {
  const flow = new GitHubWorkflow(linked, {
    authorize: () => true, repairAndRecheck: async () => ({ head: ref.head, run: 6 }),
  });
  flow.ingest(failed(5));
  const work = flow.run(flow.action!.id);
  flow.ingest({ ...failed(6), status: "passed" });
  expect(await work).toBe("done");
  expect(flow.getSnapshot()).toMatchObject({ ci: { status: "passed", run: 6 }, attempts: 1 });
});

it("fails closed if the host cannot determine authorization", async () => {
  const publish = vi.fn(async () => ({ number: 35 }));
  const flow = new GitHubWorkflow(linked, {
    publish, authorize: () => { throw new Error("policy unavailable"); },
  });
  expect(await flow.run(flow.action!.id)).toBe("denied");
  expect(publish).not.toHaveBeenCalled();
});

it("binds a discovered PR and new head without executing a stale create action", async () => {
  const publish = vi.fn(async () => ({ number: 35 }));
  const flow = new GitHubWorkflow({ ...input, goal: detail() }, { publish, authorize: () => true });
  const create = flow.action!;
  const discovered = { ...linked.ref, head: "revision-2" };
  expect(flow.syncRef(ref.head, discovered)).toBe(true);
  expect(flow.syncRef(ref.head, { ...linked.ref, head: "old" })).toBe(false);
  expect(flow.syncRef(discovered.head, { ...discovered, pr: 36 })).toBe(false);
  expect(flow.syncRef(discovered.head, { ...discovered, branch: "other" })).toBe(false);
  expect(await flow.run(create.id)).toBe("stale");
  expect(flow.action).toMatchObject({ kind: "update-pr", ...discovered });
  expect(flow.ingest(failed(3))).toBe(false);
  expect(publish).not.toHaveBeenCalled();
});

it("does not reset the PR event clock or repair budget when the branch advances", async () => {
  const flow = new GitHubWorkflow(linked, {
    authorize: () => true, repairAndRecheck: async () => ({ head: "revision-2", run: 6 }),
  });
  flow.ingest(failed(5));
  await flow.run(flow.action!.id);
  expect(flow.syncRef("revision-2", { ...linked.ref, head: "revision-3" })).toBe(true);
  expect(flow.ingest(failed(4, "revision-3"))).toBe(false);
  expect(flow.ingest(failed(6, "revision-3"))).toBe(false);
  expect(flow.ingest(failed(7, "revision-3"))).toBe(true);
  expect(flow.action).toMatchObject({ kind: "repair", attempt: 2 });
});

it("reconciles an early CI event only after the repair confirms its new head", async () => {
  const flow = new GitHubWorkflow(linked, {
    authorize: () => true, repairAndRecheck: async () => ({ head: "revision-2", run: 6 }),
  });
  flow.ingest(failed(5));
  const work = flow.run(flow.action!.id);
  const early = { ...failed(6, "revision-2"), status: "passed" } as const;
  flow.ingest(early);
  flow.ingest(failed(7, "unrelated"));
  expect(flow.getSnapshot().ci?.run).toBe(5);
  expect(await work).toBe("done");
  expect(flow.getSnapshot()).toMatchObject({ ref: { head: "revision-2" }, ci: { status: "passed", run: 6 } });
  expect(flow.ingest(early)).toBe(false);
});

it.each(["during", "after"])("keeps unresolved repair frozen when a pass arrives %s timeout", async timing => {
  const publish = vi.fn(async () => ({number: 35}));
  const flow = new GitHubWorkflow(linked, {
    authorize: () => true, publish, repairAndRecheck: async () => { throw new Error("unconfirmed"); },
  });
  flow.ingest(failed(5));
  const result = flow.run(flow.action!.id);
  if (timing === "during") flow.ingest({...failed(6), status: "passed"});
  expect(await result).toBe("failed");
  if (timing === "after") flow.ingest({...failed(6), status: "passed"});
  expect(flow.action).toMatchObject({kind: "todo", reason: "unconfirmed", run: 5});
  expect(publish).not.toHaveBeenCalled();
});
