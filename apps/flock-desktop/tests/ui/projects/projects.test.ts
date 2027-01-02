import { sessionState } from "../../../src/features/projects/agents";
import { expect, it } from "vitest";
import { buildProjects, projectHits, progress } from "../../../src/features/projects/model";
import { creationError } from "../../../src/features/projects/worktreeErrors";
import { goal, room, session, task, tree } from "./fixtures";

it("finds the right checkout by path, branch, room, goal, task or agent without searching private task output", () => {
  const alpha = tree("alpha", "D:\\Code\\site");
  alpha.current_branch = "release/client";
  const [project] = buildProjects({
    worktrees: [alpha], rooms: [room("planning", { title: "发布讨论", worktree_id: "alpha" })],
    goals: [goal([task("verify", { title: "签名检查", summary: "private output" })])],
    peers: [{ id: "dev", display_name: "Reviewer", online: true }],
  });
  for (const term of [" D:\\code ", "d:/CODE", "CLIENT", "发布讨论", "Release", "签名", "verify", "REVIEWER"]) {
    expect(projectHits(project, term)).not.toBeNull();
  }
  expect(projectHits(project, "签名")).toEqual([{ kind: "task", text: "verify · 签名检查", id: "task-verify", goalId: "g" }]);
  expect(projectHits(project, "client")).toEqual([{ kind: "worktree", text: "release/client", id: "alpha" }]);
  expect(projectHits(project, "private output")).toBeNull();
});

it("distinguishes actionable worktree errors from ambiguous responses", () => {
  const failure = (status: number, error: string) => ({ status, body: JSON.stringify({ error }) });
  const conflict = failure(500, "internal error: git worktree failed in repo: fatal: a branch named 'flock/debug' already exists");
  expect(creationError(conflict, "debug")).toBe("nameTaken");
  expect(creationError(conflict, "other")).toBe("unconfirmed");
  expect(creationError({ status: 503, body: JSON.stringify({ error: "module_required", module: "worktree" }) }, "debug")).toBe("moduleRequired");
  expect(creationError(failure(403, "do not display"), "debug")).toBe("denied");
  expect(creationError(failure(404, "filesystem error: resolve path at repo"), "debug")).toBe("checkRoot");
  expect(creationError(failure(400, "unsafe or invalid path .flock-worktrees/demo"), "debug")).toBe("destinationTaken");
  for (const error of [new Error(), { status: 500, body: "not json" }, failure(408, "timed out"), failure(503, "other")]) {
    expect(creationError(error, "debug")).toBe("unconfirmed");
  }
});

it("groups a repository's registered trees without collapsing same-name repositories", () => {
  const alpha = tree("alpha");
  const beta = tree("beta", "/code/site/");
  const other = tree("other", "/other/site");
  const projects = buildProjects({ worktrees: [alpha, beta, alpha, other] });
  expect(projects.map(p => [p.repoRoot, p.name, p.worktrees.map(w => w.record.id)])).toEqual([
    ["/code/site", "site", ["alpha", "beta"]],
    ["/other/site", "site", ["other"]],
  ]);
});

it("resolves direct, reverse and exact path bindings and places each task on its own tree", () => {
  const alpha = tree("alpha");
  alpha.record.room_id = "build";
  const beta = tree("beta");
  const [project, other] = buildProjects({
    worktrees: [alpha, beta, tree("gamma", "/other/site")],
    rooms: [
      room("planning", { worktree_id: "alpha", default_cwd: "/trees/beta" }),
      room("build"), room("test", { default_cwd: "/trees/beta/" }),
      room("repo", { default_cwd: "/code/site" }),
      room("not-a-match", { default_cwd: "/trees/betax" }),
      room("unknown-id", { worktree_id: "old", default_cwd: "/trees/alpha" }),
    ],
    goals: [goal([
      task("design"), task("test", { workspace_path: "/trees/beta" }),
      task("ship", { workspace_path: "/trees/gamma" }),
      task("unplaced", { workspace_path: "/not/registered" }), task("wrong", { goal_id: "else" }),
    ])],
  });
  expect(project.rooms.map(r => [r.room.id, r.worktree?.record.id])).toEqual([
    ["planning", "alpha"], ["build", "alpha"], ["test", "beta"], ["repo", undefined],
  ]);
  expect(project.goals[0].goal.id).toBe("g");
  expect(project.tasks.map(t => [t.task.key, t.worktree?.record.id])).toEqual([
    ["design", "alpha"], ["test", "beta"], ["unplaced", undefined],
  ]);
  expect(other.tasks.map(t => t.task.key)).toEqual(["ship"]);
});

it("uses the full goal DAG for progress, unmet dependencies and lock holders across trees", () => {
  const alpha = tree("alpha");
  alpha.record.goal_id = "g";
  const [project] = buildProjects({ worktrees: [alpha, tree("beta")], goals: [goal([
    task("ready", { status: "done" }),
    task("error", { status: "failed", workspace_path: "/trees/beta" }),
    task("downstream", { blocked_by: ["error", "ready"] }),
    task("waiting", { blocked_by: ["downstream"] }),
    task("queued", { blocked_by: ["ready"] }),
    task("locked", { blocked_by_lock_holder: "owner" }),
    task("missing", { blocked_by: ["unknown"] }),
    task("input", { status: "needs_input", question: "Which build?" }),
  ])] });
  expect(progress(project.tasks)).toEqual({ done: 1, total: 8, blocked: 5 });
  expect(project.tasks.map(t => t.status)).toEqual([
    "done", "failed", "blocked", "blocked", "pending", "locked", "blocked", "needs_input",
  ]);
  expect(project.tasks[3].blocker).toEqual({ reason: "failed", keys: ["error"] });
  expect(project.tasks[5].blocker).toEqual({ reason: "locked", keys: ["owner"] });
  expect(project.tasks[6].blocker).toEqual({ reason: "invalid", keys: ["unknown"] });
});

it("deduplicates only explicit GitHub PR references from linked task summaries", () => {
  const alpha = tree("alpha");
  alpha.record.goal_id = "g";
  const [project] = buildProjects({ worktrees: [alpha], goals: [goal([
    task("one", { summary: "See [review](https://github.com/team/site/pull/12)." }),
    task("two", { summary: "https://github.com/team/site/pull/12#discussion PR #45" }),
    task("three", { summary: "https://github.com/team/site/issues/5 https://github.com/team/site/pull/7bad" }),
    task("four", { summary: "https://example.org/https://github.com/team/site/pull/99" }),
  ])] });
  expect(project.pullRequests).toEqual([{
    url: "https://github.com/team/site/pull/12", tasks: [project.tasks[0], project.tasks[1]],
  }]);
});

it("keeps peer/session pairs scoped to the bound tree, including absent and ambiguous sessions", () => {
  const alpha = tree("alpha");
  alpha.record.session_id = "shared";
  const beta = tree("beta");
  beta.record.session_id = "unique";
  const detail = goal([task("feature", { worker_session_id: "shared", workspace_path: beta.record.path })]);
  detail.goal.origin_session = "origin";
  const [site, other] = buildProjects({
    worktrees: [alpha, beta, tree("docs", "/other/site")],
    rooms: [room("planning", {
      worktree_id: "alpha", members: ["read"], peer_sessions: { review: "shared" },
    })],
    goals: [detail],
    sessions: [
      session("dev", "shared"), session("review", "shared"), session("else", "shared"),
      session("dev", "not-on-this-project", { workspace_path: "/trees/docs" }),
      session("author", "unique"), session("ops", "path", { workspace_path: "/code/site/" }),
    ],
    peers: [{ id: "dev", display_name: "Developer", online: true }, { id: "unused", display_name: "Unused", online: false }],
  });
  expect(site.agents.map(a => a.peerId).sort()).toEqual(["author", "dev", "lead", "ops", "read", "review"]);
  const agent = (id: string) => site.agents.find(a => a.peerId === id)!;
  expect(agent("dev").name).toBe("Developer");
  expect(agent("dev").sessions.map(s => s.sessionId)).toEqual(["shared"]);
  expect(agent("dev").worktrees.map(w => w.record.id)).toEqual(["beta"]);
  expect(agent("review").worktrees.map(w => w.record.id)).toEqual(["alpha"]);
  expect(agent("ops").worktrees).toEqual([]);
  expect(agent("lead").sessions[0]).toMatchObject({ sessionId: "origin", session: null });
  expect(other.agents[0].sessions[0].sessionId).toBe("not-on-this-project");
});

it("distinguishes live, idle, offline, waiting, stalled, stale and unknown evidence", () => {
  const now = 1_800_000_000_000;
  const idle = session("dev", "s", { updated_at: now / 1000 });
  const active = { ...idle, run_state: "busy" as const };
  expect(sessionState(active, true, now)).toBe("active");
  expect(sessionState(idle, true, now)).toBe("idle");
  expect(sessionState(active, false, now)).toBe("offline");
  expect(sessionState({ ...active, run_state: "offline" }, true, now)).toBe("offline");
  expect(sessionState({ ...active, run_state: "waiting_approval" }, true, now)).toBe("waiting_approval");
  expect(sessionState({ ...active, stalled: true }, true, now)).toBe("stalled");
  expect(sessionState({ ...idle, updated_at: now - 300_001 }, true, now)).toBe("stale");
  expect(sessionState(active, true, now, true)).toBe("stale");
  expect(sessionState(null, true, now)).toBe("unknown");
  expect(sessionState({ ...active, updated_at: 0 }, undefined, now)).toBe("unknown");
});

it("follows exact room and goal references even when one side lacks a workspace or the room read is partial", () => {
  const alpha = tree("alpha");
  alpha.record.room_id = "planning";
  const beta = tree("beta");
  const betaGoal = goal();
  Object.assign(betaGoal.goal, { id: "beta-goal", room_id: "design", canonical_workspace: beta.record.path });
  const [project] = buildProjects({
    worktrees: [alpha, beta],
    rooms: [room("design", { members: ["planner"] })],
    goals: [goal([task("assemble")]), betaGoal],
  });
  expect(project.tasks[0]?.worktree?.record.id).toBe("alpha");
  expect(project.rooms.map(r => [r.room.id, r.worktree?.record.id])).toEqual([["design", "beta"]]);
  expect(project.agents.find(a => a.peerId === "planner")?.worktrees).toEqual([beta]);
});
