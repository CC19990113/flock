import type { Page } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import { goal, room, session, task, tree } from "../../tests/ui/projects/fixtures";
import { expect, test, type Desktop } from "../shared/desktop";

const repoRoot = "/code/flock";
const release = goal([
  task("build", { title: "Build desktop release", status: "done" }),
  task("verify", { title: "Verify signed installer", status: "needs_input", question: "Which signing identity should I use?" }),
  task("ship", { title: "Publish release notes", workspace_path: "/trees/alpha", blocked_by: ["verify"] }),
  task("docs", { title: "Update the quickstart guide", status: "running", summary: "https://github.com/team/flock/pull/42" }),
]);
release.goal.canonical_workspace = repoRoot;

function mockProject(desktop: Desktop) {
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: [tree("alpha", repoRoot), tree("beta", "/code/docs")] }));
  desktop.http.set("GET /api/v1/goals", () => ({ json: [release] }));
  desktop.http.set("GET /api/v1/github/project", url => {
    expect(url.searchParams.get("root")).toBe(repoRoot);
    expect(url.searchParams.get("passive")).toBe("1");
    return { json: { repo: "team/flock", rows: [] } };
  });
  desktop.http.set("GET /api/v1/github/reminders", () => ({ json: { items: [] } }));
  desktop.http.set("GET /api/v1/peers/observer/models", () => ({ json: {
    peer_id: "observer", harness_kind: "chatgpt", supports_model_override: false, models: [],
  } }));
  desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({ json: {
    room_id: "room-a", message_count: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0,
    cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {},
  } }));
  desktop.native.set("report_frontend", () => null);
  for (const path of ["/api/v1/approvals", "/api/v1/modules", "/api/v1/schedules"]) {
    desktop.http.set("GET " + path, () => ({ json: [] }));
  }
}

function projectPanel(page: Page) {
  // A room channel can keep its own tab panel mounted behind Settings.
  return page.locator('[data-slot="project-center"]').getByRole("tabpanel");
}

async function openProjects(page: Page, label: string) {
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog");
  await settings.getByRole("button", { name: label, exact: true }).click();
  return settings;
}

for (const theme of ["light", "dark"] as const) test(`keeps project actions accessible at compact widths in ${theme} mode`, async ({ page, desktop }) => {
  mockProject(desktop);
  await page.setViewportSize({ width: 550, height: 670 });
  await desktop.open({ preferences: { theme } });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Open projects").click();
  const check = async (view: string) => {
    const region = '[data-slot="project-center"]';
    const panel = page.locator(region);
    await expect(panel).toBeVisible();
    expect.soft(await panel.evaluate(el => el.scrollWidth - el.clientWidth), view).toBeLessThanOrEqual(1);
    const { violations } = await new AxeBuilder({ page }).include(region).analyze();
    expect.soft(violations.filter(rule => rule.impact === "critical" || rule.impact === "serious")
      .map(rule => [rule.id, ...rule.nodes.map(node => [node.target, node.failureSummary])]), view).toEqual([]);
  };
  await expect(button("Add project")).toBeVisible();
  await check("list");
  await button("Add project").click();
  await page.getByLabel("Repository root").fill("/code/project");
  await check("add");
  await page.keyboard.press("Escape");
  await expect(button("Add project")).toBeFocused();
  await button("Needs attention").click();
  await check("tasks");
  await page.getByRole("tab", { name: "Worktrees" }).click();
  await check("worktrees");
  await page.getByRole("tab", { name: "Agents" }).click();
  await check("agents");
  await page.getByRole("tab", { name: "Pull requests" }).click();
  await expect(page.getByLabel("PR number", { exact: true })).toBeEnabled();
  await check("pulls");
});

test("adds the first repository explicitly, reuses its worktree and passes the exact path to a goal draft", async ({ page, desktop }, info) => {
  mockProject(desktop);
  const root = "D:\\Work\\flock";
  const checkout = tree("review", root);
  checkout.record.path = "D:\\Work\\.flock-worktrees\\flock\\review";
  checkout.current_branch = checkout.record.branch = "flock/review";
  const writes: unknown[] = [];
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: { worktrees: writes.length ? [checkout] : [] } }));
  desktop.http.set("GET /api/v1/github/project", () => ({ json: { repo: null, rows: [] } }));
  desktop.native.set("choose_database_directory", () => root);
  desktop.http.set("POST /api/v1/worktrees", (_, body) => {
    writes.push(JSON.parse(body!));
    return { json: checkout };
  });
  await desktop.open({ preferences: { locale: "zh-CN" } });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("打开项目中心").click();
  await expect(page.getByText("暂无已登记的工作树。")).toBeVisible();
  await button("添加项目").click();
  await button("选择目录").click();
  await expect(page.getByLabel("仓库根目录")).toHaveValue(root);
  await page.getByLabel("工作树名称").fill("bad/name");
  await expect(button("创建工作树")).toBeDisabled();
  await page.getByLabel("工作树名称").fill("review");
  await expect(page.getByText("flock/review", { exact: true })).toBeVisible();
  await page.screenshot({ path: info.outputPath("project-add-zh.png") });
  expect(writes).toHaveLength(0);
  await button("创建工作树").click();
  await expect(projectPanel(page)).toContainText(checkout.record.path);
  expect(writes).toEqual([{ repo_root: root, name: "review", no_artifacts: true }]);
  await button("全部项目").click();
  await button("添加项目").click();
  await page.getByLabel("仓库根目录").fill(checkout.record.path);
  await expect(button("打开已有项目")).toBeVisible();
  await page.getByLabel("仓库根目录").fill("D:/Work/flock/");
  await button("打开已有项目").click();
  await button("新建目标").click();
  await expect(page.getByRole("dialog", { name: "创建长期目标" }).getByLabel("工作区路径", { exact: true })).toHaveValue(checkout.record.path);
  expect(writes).toHaveLength(1);
  expect(desktop.requests).not.toContain("POST /api/v1/goals");
});

test("creates an additional checkout in the selected project and keeps the previous search", async ({ desktop, page }, info) => {
  mockProject(desktop);
  const first = tree("alpha", repoRoot);
  const next = tree("review", repoRoot);
  next.current_branch = next.record.branch = "flock/review";
  const writes: unknown[] = [];
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: { worktrees: writes.length ? [first, next] : [first] } }));
  desktop.http.set("POST /api/v1/worktrees", (_, body) => {
    writes.push(JSON.parse(body!));
    return { json: next };
  });
  await desktop.open({ preferences: { locale: "zh-CN" } });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const search = page.getByRole("textbox", { name: /搜索项目/ });
  await button("打开项目中心").click();
  await search.fill("alpha");
  await button("工作树").click();
  await button("新建工作树").click();
  const name = page.getByLabel("工作树名称");
  await expect(name).toBeFocused();
  await expect(page.getByLabel("仓库根目录")).toHaveValue(repoRoot);
  await expect(page.getByLabel("仓库根目录")).not.toBeEditable();
  await name.fill("alpha");
  await expect(page.getByText("分支或工作树已存在，请换一个工作树名称。")).toBeVisible();
  await expect(button("创建工作树")).toBeDisabled();
  await name.press("Escape");
  await expect(button("新建工作树")).toBeFocused();
  await button("新建工作树").click();
  await name.fill("review");
  expect(writes).toHaveLength(0);
  await button("创建工作树").click();
  const trees = projectPanel(page).getByRole("article");
  await expect(trees).toHaveCount(2);
  await expect(trees.first()).toContainText("flock/review");
  await expect(button("刷新")).toBeEnabled();
  await page.screenshot({ path: info.outputPath("project-checkouts-zh.png") });
  await button("全部项目").click();
  await expect(search).toHaveValue("alpha");
  await button("添加项目").click();
  await page.getByLabel("仓库根目录").fill(next.record.path);
  await button("打开已有项目").click();
  await expect(trees.first()).toContainText("flock/review");
  expect(writes).toEqual([{ repo_root: repoRoot, name: "review", no_artifacts: true }]);
});

test("returns to the selected project, filter and tab after a task, a room and a local session", async ({ desktop, page }, info) => {
  mockProject(desktop);
  const project = goal([
    task("sign", { title: "确认安装包签名", assignee_peer: "observer", status: "needs_input", question: "这次用哪个签名身份？" }),
    task("publish", { title: "发布说明", blocked_by: ["sign"], assignee_peer: "observer" }),
    task("build", { title: "编译完成", status: "done", summary: "https://github.com/team/flock/pull/42" }),
  ]);
  Object.assign(project.goal, { room_id: "room-a", title: "桌面版发布", canonical_workspace: repoRoot });
  const build = tree("alpha", repoRoot);
  build.current_branch = build.record.branch = "release/client";
  build.dirty = true;
  desktop.http.set("GET /api/v1/goals", () => ({ json: [project] }));
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: [tree("docs", "/docs/flock"), build, tree("web", "/code/website")] }));
  desktop.http.set("GET /api/v1/rooms", () => ({ json: { rooms: [room("room-a", {
    title: "发布讨论", worktree_id: "alpha", members: ["observer"],
  })] } }));
  desktop.http.set("GET /api/v1/peers/observer/sessions", () => ({ json: [
    session("observer", "session-42", { workspace_path: "/trees/alpha", updated_at: Date.now(), title: "签名回归" }),
  ] }));
  const opened: unknown[] = [];
  desktop.native.set("open_in_harness", args => { opened.push(args); return { mode: "terminal_session", target: "observer" }; });
  await page.setViewportSize({ width: 1152, height: 736 });
  await desktop.open({ preferences: { locale: "zh-CN" } });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("打开项目中心").click();
  const search = page.getByRole("textbox", { name: /搜索项目/ });
  await expect(search).toBeVisible();
  await expect(page.getByRole("button", { name: /\/(docs|code)\/flock/ }).first()).toContainText(repoRoot);
  await expect(page.getByRole("button", { name: /\/code\/flock/ })).toContainText("确认安装包签名");
  await page.screenshot({ path: info.outputPath("project-list-zh.png") });
  await search.fill("missing");
  await expect(page.getByText("没有匹配的项目")).toBeVisible();
  await search.press("Escape");
  await expect(search).toHaveValue("");
  await search.fill("CLIENT");
  await expect(page.getByText("/docs/flock")).toHaveCount(0);
  await button("工作树 · release/client").click();
  await expect(page.getByRole("tab", { name: "工作树" })).toHaveAttribute("aria-selected", "true");
  await button("全部项目").click();
  await button("需关注").click();
  await expect(button("需关注 2")).toHaveAttribute("aria-pressed", "true");
  await page.screenshot({ path: info.outputPath("project-tasks-zh.png") });
  await button("去回答 · 确认安装包签名").click();
  const drawer = page.getByRole("dialog", { name: "确认安装包签名" });
  await expect(drawer.getByText("这次用哪个签名身份？")).toBeVisible();
  await drawer.getByRole("textbox").fill("测试输入，仅用于验证");
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await button("返回项目中心").click();
  await expect(button("需关注 2")).toHaveAttribute("aria-pressed", "true");
  await button("打开房间 · 发布讨论").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await button("打开项目中心").click();
  await expect(button("需关注 2")).toHaveAttribute("aria-pressed", "true");
  await page.getByRole("tab", { name: "工作树" }).click();
  await expect(page.getByText("有未提交的改动")).toBeVisible();
  await page.keyboard.press("Control+,");
  await button("打开项目中心").click();
  await expect(page.getByRole("tab", { name: "工作树" })).toHaveAttribute("aria-selected", "true");
  await page.getByRole("tab", { name: "Agent" }).click();
  await button("打开会话").click();
  await expect.poll(() => opened).toMatchObject([{ sessionId: "session-42", workspacePath: "/trees/alpha" }]);
  await page.getByRole("tab", { name: "PR" }).click();
  await button("填入 team/flock #42").click();
  await expect(page.getByLabel("PR 编号")).toHaveValue("42");
  expect(desktop.requests).not.toContain("POST /api/v1/github/read");
  await button("全部项目").click();
  await expect(search).toHaveValue("CLIENT");
  await page.getByRole("group", { name: repoRoot }).getByRole("button", { name: "PR", exact: true }).click();
  await expect(page.getByRole("tab", { name: "PR", exact: true })).toHaveAttribute("aria-selected", "true");
});

test("answers and reviews the exact project tasks, then returns to the updated attention list", async ({ desktop, page }) => {
  mockProject(desktop);
  const detail = goal([
    task("sign", { title: "Sign release", status: "needs_input", question: "Which signing key?" }),
    task("audit", { title: "Audit report", status: "needs_review", summary: "Reviewed the release notes." }),
  ]);
  detail.goal.canonical_workspace = repoRoot;
  const actions: unknown[] = [];
  desktop.http.set("GET /api/v1/goals", () => ({ json: [detail] }));
  desktop.http.set("POST /api/v1/goals/g/control", (_, body) => {
    const request = JSON.parse(body!);
    actions.push(request);
    const row = detail.tasks.find(t => t.id === request.task_id)!;
    row.status = request.action === "answer" ? "running" : "done";
    row.updated_at = ++detail.goal.updated_at;
    return { json: detail };
  });
  await desktop.open();
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Open projects").click();
  await button("Needs attention").click();
  await button("Answer · Sign release").click();
  const answer = page.getByRole("dialog", { name: "Sign release" });
  await answer.getByRole("textbox").fill("Fixture key");
  expect(actions).toEqual([]);
  await answer.getByRole("button", { name: "Submit Answer" }).click();
  await expect(answer.getByRole("textbox")).toHaveCount(0);
  expect(actions).toEqual([{ from_peer: "human", action: "answer", task_id: "task-sign", text: "Fixture key" }]);
  await page.keyboard.press("Escape");
  await button("Back to projects").click();
  await expect(button("Needs attention 1")).toHaveAttribute("aria-pressed", "true");
  await button("Review · Audit report").click();
  const review = page.getByRole("dialog", { name: "Audit report" });
  await expect(review.getByText("Reviewed the release notes.")).toBeVisible();
  expect(actions).toHaveLength(1);
  await review.getByRole("button", { name: "Approve Done" }).click();
  await expect(review.getByRole("button", { name: "Approve Done" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await button("Back to projects").click();
  await expect(page.getByText("No tasks need attention.", { exact: true })).toBeVisible();
  expect(actions).toHaveLength(2);
  expect(actions[1]).toEqual({ from_peer: "human", action: "approve", task_id: "task-audit" });
});

test("finds exact items across many projects, remembers the query and opens only on explicit input", async ({ page, desktop }, info) => {
  mockProject(desktop);
  const base = tree("base", repoRoot);
  const found = tree("alpha", repoRoot);
  found.current_branch = "feature/release-signing";
  const more = Array.from({ length: 40 }, (_, index) => tree("other-" + index, "/other/" + index + "/flock"));
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: [base, ...more, found] }));
  desktop.http.set("GET /api/v1/rooms", () => ({ json: { rooms: [room("room-a", {
    title: "发布讨论", worktree_id: "alpha", members: ["observer"],
  })] } }));
  await page.setViewportSize({ width: 1024, height: 720 });
  await desktop.open({ preferences: { locale: "zh-CN" } });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("打开项目中心").click();
  const search = page.getByRole("textbox", { name: /搜索项目/ });
  await search.fill("flock");
  await search.press("Enter");
  await expect(search).toBeFocused();
  await search.fill("release-signing");
  await search.press("Enter");
  await expect(projectPanel(page).getByRole("article").first()).toContainText("feature/release-signing");
  await button("全部项目").click();
  await search.fill("发布讨论");
  await expect(button("房间 · 发布讨论")).toBeVisible();
  await search.fill("observer");
  await button("Agent · Observer").click();
  await expect(projectPanel(page).getByRole("article").first()).toContainText("observer");
  await button("全部项目").click();
  await search.fill("release");
  await button("更多匹配项 (1)").click();
  await expect(button("工作树 · feature/release-signing")).toBeVisible();
  await page.screenshot({ path: info.outputPath("project-search-zh.png") });
  await search.fill("installer");
  await search.dispatchEvent("keydown", { key: "Enter", isComposing: true });
  await expect(search).toBeVisible();
  await button("任务 · verify · Verify signed installer").click();
  const drawer = page.getByRole("dialog", { name: "Verify signed installer" });
  await expect(drawer.getByText("Which signing identity should I use?")).toBeVisible();
  await page.keyboard.press("Escape");
  await button("返回项目中心").click();
  await expect(search).toHaveValue("installer");
  await search.press("Escape");
  const last = page.getByRole("button", { name: /\/other\/9\/flock/ });
  await last.click();
  await button("全部项目").click();
  await expect(last).toBeFocused();
  await expect(last).toBeInViewport();
  expect(desktop.requests).not.toContain("GET /api/v1/github/project");
  expect(desktop.requests.filter(request => /^POST .*\/(goals|rooms|worktrees|github)/.test(request))).toHaveLength(0);
});

test("binds new rooms to the chosen worktree only while its workspace is unchanged", async ({ page, desktop }, info) => {
  mockProject(desktop);
  const requests: unknown[] = [];
  desktop.http.set("GET /api/v1/peers/observer/workspaces", () => ({ json: [] }));
  desktop.http.set("POST /api/v1/rooms", (_, body) => {
    requests.push(JSON.parse(body!));
    return { status: 400, json: { error: "Fixture rejection" } };
  });
  await desktop.open({ preferences: { locale: "zh-CN" } });
  await page.getByRole("button", { name: "打开项目中心" }).click();
  await page.getByRole("group", { name: repoRoot }).getByRole("button", { name: "工作树", exact: true }).click();
  const panel = projectPanel(page);
  await page.screenshot({ path: info.outputPath("project-worktree-zh.png") });
  await panel.getByRole("button", { name: "新建房间" }).click();
  const dialog = page.getByRole("dialog", { name: "新建房间" });
  const cwd = dialog.getByLabel(/^工作区(路径)?$/);
  await expect(cwd).toHaveValue("/trees/alpha");
  if (await page.locator("[data-rooms-page]").count()) {
    const peers = dialog.getByRole("combobox", { name: "成员" });
    await peers.click();
    await peers.press("Enter");
    await peers.press("Escape");
  } else {
    await dialog.getByRole("checkbox", { name: /Observer/ }).click();
  }
  const create = dialog.getByRole("button", { name: "创建房间" });
  expect(requests).toEqual([]);
  await create.click();
  await expect(dialog.getByText(/Fixture rejection/).first()).toBeVisible();
  expect(requests).toEqual([{ members: ["observer"], default_cwd: "/trees/alpha", worktree_id: "alpha" }]);
  await cwd.fill("/code/other");
  await create.click();
  await expect.poll(() => requests.length).toBe(2);
  expect(requests[1]).toEqual({ members: ["observer"], default_cwd: "/code/other" });
  expect(desktop.requests).not.toContain("POST /api/v1/worktrees");
  await dialog.getByLabel(/首条消息/).fill("不应带入下一次对话");
  await dialog.getByRole("button", { name: "取消", exact: true }).click();
  await page.getByRole("button", { name: "打开项目中心" }).click();
  await page.getByRole("button", { name: "全部项目" }).click();
  await page.getByRole("group", { name: "/code/docs" }).getByRole("button", { name: "工作树", exact: true }).click();
  await panel.getByRole("button", { name: "新建房间" }).click();
  await expect(cwd).toHaveValue("/trees/beta");
  await expect(dialog.getByLabel(/首条消息/)).toHaveValue("");
  await expect(create).toBeDisabled();
  expect(requests).toHaveLength(2);
});

test("closing the panel during creation cannot submit twice or navigate away from the current page", async ({ page, desktop }) => {
  mockProject(desktop);
  const checkout = tree("workspace", repoRoot);
  checkout.current_branch = checkout.record.branch = "flock/workspace";
  let created = false;
  let finish!: () => void;
  const gate = new Promise<void>(resolve => { finish = resolve; });
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: created ? [checkout] : [] }));
  desktop.http.set("POST /api/v1/worktrees", async (_, body) => {
    expect(JSON.parse(body!)).toEqual({ repo_root: repoRoot, name: "workspace", no_artifacts: false });
    await gate;
    created = true;
    return { json: checkout };
  });
  await desktop.open();
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Open projects").click();
  await button("Add project").click();
  await page.getByLabel("Repository root").fill(repoRoot);
  await page.getByRole("checkbox", { name: /Reuse build artifacts/ }).check();
  try {
    await button("Create worktree").click();
    await expect(button("Creating…")).toBeDisabled();
    await button("Close settings").click();
    await button("Open projects").click();
    await expect(page.getByText(/Creating a worktree/)).toBeVisible();
    await expect(button("Add project")).toHaveCount(0);
  } finally {
    finish();
  }
  const projects = page.locator('[data-slot="project-center"]');
  await expect(projects.getByRole("button", { name: /\/code\/flock/ })).toBeVisible();
  await expect(projectPanel(page)).toHaveCount(0);
  expect(desktop.requests.filter(req => req === "POST /api/v1/worktrees")).toHaveLength(1);
});

test("keeps the form editable after a module interruption and rejects an unrelated creation receipt", async ({ page, desktop }) => {
  mockProject(desktop);
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: [] }));
  let writes = 0;
  desktop.http.set("POST /api/v1/worktrees", () => {
    writes++;
    if (writes === 1) return { status: 503, json: { error: "module_required", module: "worktree" } };
    const other = tree("workspace", "/other/project");
    other.current_branch = other.record.branch = "flock/workspace";
    return { json: other };
  });
  await desktop.open();
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Open projects").click();
  await button("Add project").click();
  await page.getByLabel("Repository root").fill(repoRoot);
  await button("Create worktree").click();
  await expect(button("Open Modules")).toBeVisible();
  await expect(button("Create worktree")).toBeDisabled();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await button("Open Modules").click();
  await button("Back to projects").click();
  await expect(page.getByLabel("Repository root")).toHaveValue(repoRoot);
  await expect(button("Create worktree")).toBeEnabled();
  expect(writes).toBe(1);
  await button("Create worktree").click();
  await expect(page.getByRole("alert")).toContainText("Creation could not be confirmed");
  await expect(page.getByText("/other/project")).toHaveCount(0);
  expect(writes).toBe(2);
});

test("an unconfirmed create is never replayed and a refresh recovers the registered checkout", async ({ page, desktop }) => {
  mockProject(desktop);
  let writes = 0;
  desktop.http.set("GET /api/v1/worktrees", () => ({ json: writes ? [tree("workspace", repoRoot)] : [] }));
  desktop.http.set("POST /api/v1/worktrees", () => {
    writes++;
    return { status: 500, json: { error: "internal details" } };
  });
  await desktop.open();
  const settings = await openProjects(page, "Projects");
  const button = (name: string) => settings.getByRole("button", { name, exact: true });
  await button("Add project").click();
  await settings.getByLabel("Repository root").fill(repoRoot);
  await button("Create worktree").click();
  await expect(settings.getByRole("alert")).toContainText("Creation could not be confirmed");
  await expect(button("Create worktree")).toHaveCount(0);
  await button("Refresh projects").click();
  await expect(settings.getByRole("button", { name: /\/code\/flock/ })).toBeVisible();
  expect(writes).toBe(1);
});

test("project tabs support keyboard navigation and keep task filters and PR input", async ({ desktop, page }, info) => {
  mockProject(desktop);
  await desktop.open();
  const settings = await openProjects(page, "Projects");
  const project = settings.getByRole("button", { name: new RegExp(repoRoot) });
  await expect(project).toContainText("1/4 tasks done");
  await expect(project).toContainText("2 need attention");
  await page.screenshot({ path: info.outputPath("projects-light.png") });
  await project.click();
  await expect(settings.getByRole("heading", { name: "flock", exact: true })).toBeFocused();
  const tablist = settings.getByRole("tablist", { name: "Project sections" });
  const tabs = tablist.getByRole("tab");
  const tasks = tablist.getByRole("tab", { name: "Tasks" });
  const pulls = tablist.getByRole("tab", { name: "Pull requests" });
  const visiblePanel = settings.getByRole("tabpanel");
  await expect(tasks).toHaveAttribute("aria-selected", "true");
  await expect(visiblePanel).toHaveCount(1);
  const attention = settings.getByRole("button", { name: "Needs attention 2" });
  await attention.click();
  await expect(attention).toHaveAttribute("aria-pressed", "true");
  await expect(visiblePanel).toContainText("Which signing identity should I use?");
  await expect(visiblePanel).toContainText("Publish release notes");
  await expect(visiblePanel).not.toContainText("Build desktop release");
  await page.screenshot({ path: info.outputPath("tasks-light.png") });

  await tasks.focus();
  await page.keyboard.press("ArrowRight");
  await expect(tabs.nth(1)).toBeFocused();
  await expect(visiblePanel).toContainText("/trees/alpha");
  await page.keyboard.press("ArrowRight");
  await expect(tabs.nth(2)).toBeFocused();
  await expect(visiblePanel).toContainText("Agents and sessions");
  await page.keyboard.press("End");
  await expect(pulls).toBeFocused();
  await expect(visiblePanel).toHaveCount(1);
  const repo = visiblePanel.getByRole("textbox", { name: "Repository" });
  const number = visiblePanel.getByRole("textbox", { name: "PR number" });
  await expect(repo).toHaveValue("team/flock");
  await number.fill("42");
  await pulls.focus();
  await page.keyboard.press("Home");
  await expect(tasks).toBeFocused();
  await expect(attention).toHaveAttribute("aria-pressed", "true");
  await expect(settings.getByRole("textbox", { name: "PR number" })).toHaveCount(0);
  const hiddenNumber = settings.getByLabel("PR number", { exact: true });
  await hiddenNumber.evaluate((input: HTMLElement) => input.focus());
  await expect(tasks).toBeFocused();
  await pulls.click();
  await expect(number).toHaveValue("42");
  await settings.getByRole("button", { name: "All projects" }).click();
  await expect(project).toBeFocused();
});

test("dark, narrow project view fits the available space and recovers from a stale worktree list", async ({ desktop, page }, info) => {
  mockProject(desktop);
  let reply: "data" | "error" | "empty" = "data";
  const longRoot = "/code/" + "long-repository-name-".repeat(5) + "flock";
  desktop.http.set("GET /api/v1/worktrees", () => reply === "error" ? { status: 503, json: {} }
    : { json: reply === "empty" ? [] : [tree("alpha", longRoot)] });
  desktop.http.set("GET /api/v1/github/project", () => ({ json: { repo: null, rows: [] } }));
  await page.setViewportSize({ width: 550, height: 620 });
  await desktop.open({ preferences: { locale: "zh-CN", theme: "dark" } });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  const settings = await openProjects(page, "项目中心");
  const project = settings.getByRole("button", { name: /long-repository-name/ });
  await project.click();
  const tablist = settings.getByRole("tablist", { name: "项目栏目" });
  await expect(tablist.getByRole("tab")).toHaveCount(4);
  reply = "error";
  await settings.getByRole("button", { name: "刷新", exact: true }).click();
  await expect(settings.getByText("当前显示上次成功读取的工作树。刷新后可查看最新变化。")).toBeVisible();
  await expect(settings.getByRole("heading", { name: longRoot.split("/").pop() })).toBeVisible();
  await tablist.getByRole("tab", { name: "工作树" }).click();
  await expect(settings.getByRole("tabpanel")).toContainText("/trees/alpha");
  await expect(settings.getByRole("button", { name: "新建房间", exact: true })).toBeDisabled();
  await expect(settings.getByRole("button", { name: "新建工作树", exact: true })).toBeDisabled();
  await expect(settings.getByRole("button", { name: "新建目标", exact: true })).toBeDisabled();
  const overflow = await tablist.evaluate(node => {
    const scroller = node.closest(".overflow-auto")!;
    return Math.max(node.scrollWidth - node.clientWidth, scroller.scrollWidth - scroller.clientWidth);
  });
  expect(overflow).toBeLessThanOrEqual(1);
  await page.screenshot({ path: info.outputPath("stale-dark-narrow.png") });
  reply = "empty";
  await settings.getByRole("button", { name: "重试", exact: true }).click();
  await expect(settings.getByRole("heading", { name: "暂无已登记的工作树。" })).toBeVisible();
  await expect(settings.getByText("当前显示上次成功读取的工作树。刷新后可查看最新变化。")).toHaveCount(0);
  await expect(tablist).toHaveCount(0);
});
