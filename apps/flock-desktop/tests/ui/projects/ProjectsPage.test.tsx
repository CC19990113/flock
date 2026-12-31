import { act } from "react";
import { expect, it, vi } from "vitest";
import { ProjectsPage, type ProjectsPageProps } from "../../../src/features/projects/ProjectsPage";
import { keyboardHost } from "../shared/keyboardHost";
import { goal, room, session, task, tree } from "./fixtures";

async function selectTab(ui: Awaited<ReturnType<typeof keyboardHost>>, label: string) {
  await ui.press(ui.role("tab").find(tab => tab.textContent === label)!, "Enter");
}

function props(extra: Partial<ProjectsPageProps> = {}): ProjectsPageProps {
  return {
    locale: "en", online: true, sleeping: false, failedReads: [],
    rooms: [], peers: [], sessions: [], goals: [],
    listWorktrees: vi.fn(async () => []), refreshAll: vi.fn(async () => {}),
    ...extra,
  };
}

it("loads on entry and retries a failed read without exposing the error or treating it as empty", async () => {
  const ui = await keyboardHost();
  let reject!: (reason: Error) => void;
  const list = vi.fn<ProjectsPageProps["listWorktrees"]>()
    .mockImplementationOnce(() => new Promise((_, fail) => { reject = fail; }))
    .mockResolvedValue([]);
  const data = props({ listWorktrees: list });
  await ui.render(<ProjectsPage {...data} />);
  expect(ui.container.textContent).toContain("Loading projects");
  expect(list).toHaveBeenCalledWith(undefined, { signal: expect.any(AbortSignal) });
  await act(async () => reject(new Error("internal detail")));
  expect(ui.role("alert")[0].textContent).toContain("Could not load worktrees");
  expect(ui.container.textContent).not.toMatch(/internal detail|No registered/);
  await ui.click("Retry");
  expect(data.refreshAll).toHaveBeenCalledWith({ passive: true, includeSessions: true });
  expect(ui.container.textContent).toContain("No registered worktrees");
  expect(ui.role("alert")).toHaveLength(0);
});

it("opens a single repository, reports current vs registered branches, then restores focus to its list button", async () => {
  const ui = await keyboardHost();
  const alpha = tree("alpha");
  const beta = tree("beta");
  beta.exists = false;
  const data = props({
    listWorktrees: async () => [alpha, beta, tree("private", "/other/site")],
    rooms: [room("planning", { worktree_id: "alpha" })],
    goals: [goal([task("build", { status: "done" }), task("deploy")])],
  });
  await ui.render(<ProjectsPage {...data} />);
  const button = () => ui.nodes("button").find(b => b.textContent.includes("/code/site"))!;
  expect(button().textContent).toContain("2 worktrees");
  expect(button().textContent).toContain("1/2");
  await ui.fire(button(), "click");
  expect(document.activeElement).toBe(ui.nodes("h2")[0]);
  await selectTab(ui, "Worktrees");
  expect(ui.container.textContent).toContain("/trees/alpha");
  expect(ui.container.textContent).toContain("Registered branch");
  expect(ui.container.textContent).toContain("feature/alpha");
  expect(ui.container.textContent).toContain("Missing on disk");
  expect(ui.container.textContent).toContain("planning");
  expect(ui.container.textContent).not.toContain("/other/site");
  await ui.click("All projects");
  expect(document.activeElement).toBe(button());
  expect(ui.container.textContent).toContain("/other/site");
});

it("shows localized goal progress, task routing, actionable blockers and attributed PRs only", async () => {
  const ui = await keyboardHost();
  const data = props({
    locale: "zh-CN",
    listWorktrees: async () => [tree("alpha"), tree("beta")],
    rooms: [room("planning", { worktree_id: "alpha" })],
    goals: [goal([
      task("compile", { status: "failed" }),
      task("test", { blocked_by: ["compile"], workspace_path: "/trees/beta" }),
      task("package", { blocked_by_lock_holder: "owner" }),
      task("upload", { status: "needs_input", question: "Which build?" }),
      task("deploy", { status: "done", summary: "private notes https://github.com/team/site/pull/45" }),
    ])],
  });
  await ui.render(<ProjectsPage {...data} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  const text = ui.container.textContent;
  for (const label of ["Release", "1/5", "上游失败", "锁持有者", "owner", "等待输入", "Which build?", "关联 PR", "team/site/pull/45"]) {
    expect(text).toContain(label);
  }
  expect(text).not.toContain("private notes");
  const testRow = ui.nodes("li").find(row => row.textContent.includes("test"))!;
  expect(testRow.textContent).toContain("beta");
  expect(testRow.textContent).toContain("compile");
  expect(testRow.textContent).not.toContain("alpha");
});

it("links each session to its peer and tree, and invalidates live states on a failed session read", async () => {
  const ui = await keyboardHost();
  const now = Date.now();
  const data = props({
    listWorktrees: async () => [tree("alpha")],
    rooms: [room("planning", { worktree_id: "alpha", members: ["away", "missing"] })],
    peers: [{ id: "away", display_name: "Reviewer", online: false }],
    sessions: [
      session("dev", "busy-s", { updated_at: now, workspace_path: "/trees/alpha", run_state: "busy" }),
      session("idle-dev", "rest", { updated_at: now, workspace_path: "/trees/alpha" }),
      session("old", "stale-s", { updated_at: now - 600_000, workspace_path: "/trees/alpha" }),
      session("dev", "unlinked", { updated_at: now, workspace_path: "/another" }),
    ],
  });
  await ui.render(<ProjectsPage {...data} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await selectTab(ui, "Agents");
  const text = ui.container.textContent;
  for (const label of ["Agents", "Reviewer", "Offline", "Unknown", "busy-s", "Active", "Idle", "Stale"]) {
    expect(text).toContain(label);
  }
  expect(text).not.toContain("unlinked");
  await ui.render(<ProjectsPage {...data} failedReads={["sessions"]} />);
  expect(ui.container.textContent).toContain("Stale data");
  expect(ui.container.textContent).not.toContain("Active");
  expect(ui.container.textContent).toContain("busy-s");
});

it("does not wake a sleeping or offline Hub and discards a superseded result", async () => {
  const ui = await keyboardHost();
  let finish!: (value: ReturnType<typeof tree>[]) => void;
  const list = vi.fn<ProjectsPageProps["listWorktrees"]>()
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue([tree("live")]);
  const data = props({ listWorktrees: list });
  await ui.render(<ProjectsPage {...data} sleeping />);
  expect(list).not.toHaveBeenCalled();
  expect(ui.container.textContent).toContain("Hub asleep");
  await ui.render(<ProjectsPage {...data} />);
  await ui.render(<ProjectsPage {...data} online={false} />);
  expect(list.mock.calls[0][1].signal.aborted).toBe(true);
  expect(ui.container.textContent).toContain("Hub offline");
  expect(ui.button("Refresh").attrs.has("disabled")).toBe(true);
  await ui.render(<ProjectsPage {...data} />);
  await act(async () => finish([tree("old", "/old")]));
  expect(ui.container.textContent).not.toContain("/old");
  expect(ui.container.textContent).toContain("/code/site");
});

it("keeps a dated snapshot on a timeout and clears stale data on a confirmed empty refresh", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout", "Date"] });
  try {
    const ui = await keyboardHost();
    const list = vi.fn<ProjectsPageProps["listWorktrees"]>()
      .mockResolvedValueOnce([tree("alpha")])
      .mockImplementationOnce(() => new Promise(() => {}))
      .mockResolvedValue([]);
    await ui.render(<ProjectsPage {...props({ listWorktrees: list })} />);
    expect(ui.container.textContent).toContain("Worktrees updated");
    await act(async () => { vi.advanceTimersByTime(330_000); });
    expect(ui.container.textContent).toContain("Showing the last worktree list");
    await ui.click("Refresh");
    await act(async () => { vi.advanceTimersByTime(20_000); });
    expect(list.mock.calls[1][1].signal.aborted).toBe(true);
    expect(ui.container.textContent).toContain("/code/site");
    expect(ui.role("alert")).toHaveLength(1);
    await ui.click("Retry");
    expect(ui.container.textContent).toContain("No registered worktrees");
    expect(ui.container.textContent).not.toMatch(/Stale data|\/code\/site/);
  } finally {
    vi.useRealTimers();
  }
});

it("passes the selected project and only its worktrees to optional detail extensions", async () => {
  const ui = await keyboardHost();
  const alpha = tree("alpha");
  const data = props({
    listWorktrees: async () => [alpha, tree("outside", "/other")],
    extensions: {
      renderWorktreeRisk: ({ project, worktree }) => <span>risk {project.repoRoot} {worktree.record.id}</span>,
      renderCost: ({ project, locale }) => <span>cost {project.name} {locale}</span>,
      renderTodos: ({ project, stale }) => <span>todos {project.tasks.length} {stale ? "stale" : "ready"}</span>,
    },
  });
  await ui.render(<ProjectsPage {...data} />);
  expect(ui.container.textContent).not.toContain("risk");
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await selectTab(ui, "Worktrees");
  expect(ui.container.textContent).toContain("risk /code/site alpha");
  await selectTab(ui, "Agents");
  expect(ui.container.textContent).not.toContain("outside");
  expect(ui.container.textContent).toContain("cost site en");
  expect(ui.container.textContent).toContain("todos 0 ready");
  await ui.render(<ProjectsPage {...data} failedReads={["goals"]} />);
  expect(ui.container.textContent).toContain("todos 0 stale");
});

it("does not claim an empty Hub or a missing directory when the response lacks evidence", async () => {
  const ui = await keyboardHost();
  const partial = tree("partial");
  Reflect.deleteProperty(partial, "exists");
  const list = vi.fn<ProjectsPageProps["listWorktrees"]>()
    .mockResolvedValueOnce([tree("unknown", "")])
    .mockResolvedValue([partial]);
  await ui.render(<ProjectsPage {...props({ listWorktrees: list })} />);
  expect(ui.container.textContent).toContain("Missing repository or worktree identity");
  expect(ui.container.textContent).not.toContain("No registered worktrees");
  await ui.click("Refresh");
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await selectTab(ui, "Worktrees");
  expect(ui.container.textContent).not.toContain("Missing on disk");
  expect(ui.container.textContent).toContain("Unknown");
  expect(ui.container.textContent).toContain("No explicit PR references");
});

it("keeps referenced IDs visible without inventing details and identifies the task's exact worker session", async () => {
  const ui = await keyboardHost();
  const alpha = tree("alpha");
  Object.assign(alpha.record, { room_id: "unread-room", goal_id: "unread-goal", session_id: "unread-session" });
  const data = props({
    listWorktrees: async () => [alpha],
    rooms: [room("planning", { worktree_id: "alpha" })],
    goals: [goal([task("assemble", { worker_session_id: "worker-7" })])],
  });
  await ui.render(<ProjectsPage {...data} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await selectTab(ui, "Worktrees");
  for (const label of ["unread-room", "unread-goal", "unread-session"]) {
    expect(ui.container.textContent).toContain(label);
  }
  await selectTab(ui, "Tasks");
  expect(ui.nodes("li").find(row => row.textContent.includes("assemble"))?.textContent).toContain("worker-7");
});

it("lets users narrow the project to tasks that need attention and return to all tasks", async () => {
  const ui = await keyboardHost();
  await ui.render(<ProjectsPage {...props({
    listWorktrees: async () => [tree("alpha")],
    rooms: [room("planning", { worktree_id: "alpha" })],
    goals: [goal([
      task("broken-build", { status: "failed" }),
      task("review-release", { status: "needs_review" }),
      task("finished-docs", { status: "done" }),
      task("queued-cleanup"),
    ])],
  })} />);
  const project = ui.nodes("button").find(b => b.textContent.includes("/code/site"))!;
  expect(project.textContent).toContain("2 need attention");
  await ui.fire(project, "click");
  expect(ui.container.textContent).toContain("finished-docs");
  await ui.click("Needs attention 2");
  expect(ui.button("Needs attention 2").attrs.get("aria-pressed")).toBe("true");
  expect(ui.container.textContent).toContain("broken-build");
  expect(ui.container.textContent).toContain("review-release");
  expect(ui.container.textContent).not.toMatch(/finished-docs|queued-cleanup/);
  await ui.click("All tasks 4");
  expect(ui.container.textContent).toContain("finished-docs");
});

it("opens tasks first and reveals only the selected project section", async () => {
  const ui = await keyboardHost();
  await ui.render(<ProjectsPage {...props({ listWorktrees: async () => [tree("alpha")] })} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  const tabs = ui.role("tab");
  expect(tabs[0].textContent).toContain("Tasks");
  expect(tabs[0].attrs.get("aria-selected")).toBe("true");
  await selectTab(ui, "Worktrees");
  const tasksPanel = ui.role("tabpanel").find(node => node.attrs.get("id") === tabs[0].attrs.get("aria-controls"));
  expect(tasksPanel?.hidden).toBe(true);
  expect(tabs[1].attrs.get("aria-selected")).toBe("true");
  const panel = ui.role("tabpanel").find(node => node.attrs.get("id") === tabs[1].attrs.get("aria-controls"));
  expect(panel?.attrs.has("hidden")).toBe(false);
  expect(panel?.textContent).toContain("/trees/alpha");
});

it("opens the PR section when launched from a matching PR reminder", async () => {
  const ui = await keyboardHost();
  await ui.render(<ProjectsPage {...props({
    listWorktrees: async () => [tree("alpha"), tree("other", "/other/site")],
    extensions: {
      initialRoot: "/code/site", initialPanel: "pulls",
      renderPullRequests: ({ project }) => <p>PR data for {project.repoRoot}</p>,
    },
  })} />);
  expect(ui.role("tab").find(tab => tab.textContent === "Pull requests")?.attrs.get("aria-selected")).toBe("true");
  expect(ui.role("tabpanel").find(panel => !panel.hidden)?.textContent).toContain("PR data for /code/site");
});

it("routes a missing worktree module to installation, without a generic error", async () => {
  const ui = await keyboardHost();
  const onOpenModules = vi.fn();
  const listWorktrees = vi.fn().mockRejectedValueOnce(Object.assign(new Error(), {
    status: 503, body: JSON.stringify({ error: "module_required", module: "worktree" }),
  })).mockResolvedValue([]);
  await ui.render(<ProjectsPage {...props({ listWorktrees, onOpenModules })} />);
  expect(ui.container.textContent).not.toContain("Could not load worktrees");
  await ui.click("Install module");
  expect(onOpenModules).toHaveBeenCalledOnce();
  await ui.click("Retry");
  expect(ui.container.textContent).toContain("No registered worktrees");
});
