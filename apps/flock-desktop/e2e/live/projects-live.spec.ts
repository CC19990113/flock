import { execFileSync } from "node:child_process";
import { mkdir, readFile, realpath, symlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import type { WorktreeStatusView } from "../../src/types";
import { expect, test } from "./hub";

test.use({ startIndexed: false, startWorktree: true });

async function makeRepository(home: string) {
  const root = join(home, "Desktop 项目");
  await mkdir(root);
  const { SystemRoot, WINDIR, ComSpec, PATHEXT } = process.env;
  const git = (...args: string[]) => execFileSync("git", args, {
    cwd: root, windowsHide: true, encoding: "utf8",
    env: { SystemRoot, WINDIR, ComSpec, PATHEXT, PATH: process.env.PATH,
      GIT_CONFIG_NOSYSTEM: "1", HOME: home, USERPROFILE: home, GIT_TERMINAL_PROMPT: "0" },
  }).trim();
  git("init", "--quiet", "--initial-branch=main");
  await writeFile(join(root, "README.md"), "committed\n");
  git("add", "README.md");
  git("-c", "user.name=Desktop Test", "-c", "user.email=desktop@example.invalid", "commit", "-qm", "fixture");
  return { root, git };
}

test("registers a separate checkout and reopens the same project without changing the original files", async ({ page, hub }) => {
  const home = await realpath(hub.home);
  const { root, git } = await makeRepository(home);
  await writeFile(join(root, "README.md"), "work in progress\n");
  const originalHead = git("rev-parse", "HEAD");
  const expected = join(home, ".flock-worktrees", "Desktop 项目", "preview");
  const writes: string[] = [];
  page.on("request", req => {
    const path = new URL(req.url()).pathname;
    if (req.method() === "POST" && /^\/api\/v1\/(?:worktrees|github|goals|rooms)(?:\/|$)/.test(path)) writes.push(path);
  });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const worktrees = () => hub.request<{ worktrees: WorktreeStatusView[] }>("/api/v1/worktrees");
  await page.getByText("Skip for now", { exact: true }).click();
  await button("Open projects").click();
  await button("Add project").click();
  await page.getByLabel("Repository root").fill(root);
  await page.getByLabel("Worktree name").fill("preview");
  await expect(page.getByText("flock/preview", { exact: true })).toBeVisible();
  expect((await worktrees()).worktrees).toHaveLength(0);
  expect(writes).toEqual([]);
  const [response] = await Promise.all([
    page.waitForResponse(res => res.request().method() === "POST" && res.url().endsWith("/api/v1/worktrees")),
    button("Create worktree").click(),
  ]);
  expect(response.status()).toBe(200);
  const panel = page.getByRole("tabpanel", { name: "Worktrees", exact: true });
  await expect(panel).toContainText(expected);
  await expect(panel).toContainText("flock/preview");
  const snapshot = (await worktrees()).worktrees;
  expect(snapshot).toMatchObject([{ exists: true, dirty: false, current_branch: "flock/preview",
    record: { repo_root: root, path: expected, name: "preview" } }]);
  expect(git("branch", "--show-current")).toBe("main");
  expect(git("rev-parse", "HEAD")).toBe(originalHead);
  expect(git("-C", expected, "rev-parse", "HEAD")).toBe(originalHead);
  expect(await readFile(join(root, "README.md"), "utf8")).toBe("work in progress\n");
  expect(await readFile(join(expected, "README.md"), "utf8")).toBe("committed\n");
  await writeFile(join(expected, "README.md"), "changed independently\n");
  await button("Refresh").click();
  await expect(panel.getByText("Uncommitted changes")).toBeVisible();
  await button("Close settings").click();
  await button("Open projects").click();
  await expect(panel).toContainText(expected);
  await panel.getByRole("button", { name: "New room", exact: true }).click();
  const room = page.getByRole("dialog", { name: "New room", exact: true });
  await expect(room.getByLabel(/^Workspace( path)?$/)).toHaveValue(expected);
  await page.keyboard.press("Escape");
  await expect(room).toHaveCount(0);
  await button("Open projects").click();
  await button("New goal").click();
  await expect(page.getByRole("dialog", { name: "Create Long-term Goal" })
    .getByLabel("Workspace path", { exact: true })).toHaveValue(expected);
  expect(writes).toEqual(["/api/v1/worktrees"]);
});

test("corrects an invalid repository and a branch conflict without losing the form or overwriting files", async ({ page, hub }) => {
  const home = await realpath(hub.home);
  const { root, git } = await makeRepository(home);
  const other = join(home, "not a repository");
  await mkdir(other);
  git("branch", "flock/preview");
  const original = git("rev-parse", "flock/preview");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const create = async () => {
    const [response] = await Promise.all([
      page.waitForResponse(res => res.request().method() === "POST" && res.url().endsWith("/api/v1/worktrees")),
      button("Create worktree").click(),
    ]);
    return response;
  };
  await page.getByText("Skip for now", { exact: true }).click();
  await button("Open projects").click();
  await button("Add project").click();
  const path = page.getByLabel("Repository root");
  const name = page.getByLabel("Worktree name");
  await path.fill(other);
  await name.fill("preview");
  expect((await create()).ok()).toBe(false);
  await expect(page.getByRole("alert")).toContainText("root of a Git repository");
  await expect(path).toBeFocused();
  await expect(name).toHaveValue("preview");
  await path.fill(root);
  expect((await create()).ok()).toBe(false);
  await expect(page.getByRole("alert")).toContainText("already exists");
  await expect(name).toBeFocused();
  await expect(path).toHaveValue(root);
  expect(await hub.request("/api/v1/worktrees")).toEqual({ worktrees: [] });
  await name.fill("another");
  const alias = join(home, "alias");
  await symlink(root, alias, process.platform === "win32" ? "junction" : "dir");
  await path.fill(alias);
  expect((await create()).ok()).toBe(true);
  await expect(page.getByRole("tabpanel", { name: "Worktrees", exact: true })).toContainText("flock/another");
  await expect(page.getByRole("heading", { name: "Desktop 项目" })).toBeVisible();
  await button("New worktree").click();
  await expect(path).toHaveValue(root);
  await name.fill("further");
  expect((await create()).ok()).toBe(true);
  const trees = page.getByRole("tabpanel", { name: "Worktrees", exact: true }).getByRole("article");
  await expect(trees).toHaveCount(2);
  await expect(trees.first()).toContainText("flock/further");
  await expect(trees.last()).toContainText("flock/another");
  const first = join(home, ".flock-worktrees", "Desktop 项目", "another");
  const second = join(home, ".flock-worktrees", "Desktop 项目", "further");
  await writeFile(join(second, "README.md"), "second only\n");
  expect(await readFile(join(first, "README.md"), "utf8")).toBe("committed\n");
  expect(git("-C", second, "branch", "--show-current")).toBe("flock/further");
  expect(git("rev-parse", "flock/preview")).toBe(original);
  expect(git("branch", "--show-current")).toBe("main");
});

test.describe("without the Worktree module", () => {
  test.use({ startWorktree: false });
  test("directs the user to Modules without installing anything", async ({ page, hub }) => {
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const writes: string[] = [];
    page.on("request", req => {
      const path = new URL(req.url()).pathname;
      if (req.method() !== "GET" && /^\/api\/v1\/(modules|worktrees)(?:\/|$)/.test(path)) writes.push(path);
    });
    await page.getByText("Skip for now", { exact: true }).click();
    await button("Open projects").click();
    await expect(page.getByText(/Install or enable the Worktree module/)).toBeVisible();
    await expect(button("Add project")).toHaveCount(0);
    await button("Open Modules").click();
    await expect(page.getByRole("heading", { name: "Modules", exact: true })).toBeVisible();
    await button("Back to projects").click();
    await expect(page.getByText(/Install or enable the Worktree module/)).toBeVisible();
    expect(writes).toEqual([]);
    expect(await hub.request("/api/v1/modules/worktree")).toMatchObject({ running: false });
  });
});
