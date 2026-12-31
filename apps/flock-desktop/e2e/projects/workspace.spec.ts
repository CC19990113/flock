import type { Page } from "@playwright/test";
import { goal, task, tree } from "../../tests/ui/projects/fixtures";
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

async function openProjects(page: Page, label: string) {
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog");
  await settings.getByRole("button", { name: label, exact: true }).click();
  return settings;
}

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
