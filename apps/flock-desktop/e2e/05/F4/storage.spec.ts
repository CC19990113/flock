import { expect, test, type Desktop } from "../../shared/desktop";
import { getMessages } from "../../../src/i18n";
import { federation } from "../../../tests/ui/shared/data";
import { diff, origin, summary } from "../../../tests/ui/05/F4/cases";

const read = "GET /api/v1/workspaces/storage";
const path = "/api/v1/workspaces/projections/origin-a";
const connections = process.env.VITE_FLOCK_UI_CONNECTIONS === "1";

async function openWorkspace(desktop: Desktop, locale: "en" | "zh-CN" = "en") {
  const { page } = desktop;
  const t = getMessages(locale);
  await desktop.open({ preferences: { locale } });
  await page.getByRole("button", { name: t.app.tabs.federation.nav, exact: true }).click();
  const name = connections ? /Workspace|工作区/i : t.federation.tabAdvanced;
  await page.getByRole("tab", { name }).click();
  const section = page.getByRole("region", { name: t.federation.workspaceStorageTitle, exact: true });
  await expect(section).toBeVisible();
  return section;
}

test("read failure, retry, stale snapshot and confirmed empty are distinct", async ({ desktop }) => {
  let readCount = 0;
  desktop.http.set(read, () => {
    readCount++;
    if (readCount === 1) return { status: 500, json: { error: "storage unavailable" } };
    if (readCount === 2) return { json: summary };
    if (readCount === 3) return { json: { ...summary, items: null } };
    return { json: { ...summary, items: [] } };
  });
  const section = await openWorkspace(desktop);
  const empty = section.getByText(getMessages("en").federation.workspaceNoProjectionsHint);
  await expect(section.getByRole("alert")).toBeVisible();
  await expect(empty).toHaveCount(0);
  await section.getByRole("button", { name: "Retry" }).click();
  await expect(section.getByText("origin-a", { exact: true })).toBeVisible();
  await section.getByRole("button", { name: "Refresh" }).click();
  await expect(section.getByRole("alert")).toContainText("last successful result");
  await expect(section.getByRole("button", { name: "Delete" })).toBeDisabled();
  await section.getByRole("button", { name: "Retry" }).click();
  await expect(empty).toBeVisible();
  await expect(section.getByRole("progressbar")).toBeVisible();
});

test("Chinese diagnostics and long paths stay readable, cancelling deletion restores focus", async ({ desktop, page }) => {
  const t = getMessages("zh-CN").federation;
  desktop.http.set(read, () => ({ json: {
    ...summary, items: [{ ...origin, path_exists: false, local_path: "/fixture/" + "长路径".repeat(100),
      expires_at: 1, last_error: "directory unavailable" }],
  } }));
  const section = await openWorkspace(desktop, "zh-CN");
  await expect(section.getByText("路径不存在")).toBeVisible();
  await expect(section.getByText(/已于.*到期/)).toBeVisible();
  await expect(section.getByText(/directory unavailable/)).toBeVisible();
  await expect(section.getByRole("button", { name: t.workspaceDiffBtn })).toBeDisabled();
  expect(await section.evaluate(element => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
  const remove = section.getByRole("button", { name: t.workspaceDeleteBtn, exact: true });
  await remove.press("Enter");
  await expect(page.getByRole("alertdialog")).toContainText("origin-a");
  await page.keyboard.press("Escape");
  await expect(remove).toBeFocused();
  expect(desktop.requests).not.toContain("DELETE " + path);
});

test("disconnect keeps the snapshot read-only until storage readback completes", async ({ desktop }) => {
  desktop.http.set(read, () => ({ json: summary }));
  const section = await openWorkspace(desktop);
  const remove = section.getByRole("button", { name: "Delete", exact: true });
  await expect(remove).toBeEnabled();
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  desktop.http.set(read, async () => {
    await pending;
    return { json: summary };
  });
  try {
    await desktop.disconnect();
    await expect(section.getByText(/Offline\. Stored details/)).toBeVisible({ timeout: 750 });
    await expect(section.getByText("origin-a", { exact: true })).toBeVisible();
    await expect(remove).toBeDisabled();
    await expect(section.getByRole("button", { name: "Rollback Backup" })).toBeDisabled();
    await expect(section.getByRole("button", { name: "Clean Expired & Orphan Blobs" })).toBeDisabled();
    await expect(section.getByText("Refreshing…")).toBeVisible();
    await expect(remove).toBeDisabled();
  } finally {
    finish();
  }
  await expect(remove).toBeEnabled();
  expect(desktop.requests).not.toContain("DELETE " + path);
});

test("file changes expand individually and a conflict blocks applying the entire revision", async ({ desktop, page }) => {
  desktop.http.set(read, () => ({ json: summary }));
  desktop.http.set("GET " + path + "/diff", () => ({ json: {
    ...diff, conflicts: [{ path: "notes.md", reason: "locally edited" }],
    diffs: [{ ...diff.diffs[0], unified_diff: "+new content" },
      { change: "deleted", path: "old.md", unified_diff: "-old content", eol_only: false }],
  } }));
  const section = await openWorkspace(desktop);
  const open = section.getByRole("button", { name: "Diff / Conflicts" });
  await open.press("Enter");
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("locally edited");
  await expect(dialog.getByRole("button", { name: "Apply Clean Diff" })).toBeDisabled();
  await dialog.locator("summary").filter({ hasText: "main.ts" }).press("Enter");
  await expect(dialog.getByText("+new content")).toBeVisible();
  await expect(dialog.getByText("-old content")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(open).toBeFocused();
  expect(desktop.requests).not.toContain("POST " + path + "/apply");
});

test("a changed revision prevents a write even after the diff has opened", async ({ desktop, page }) => {
  let item = origin;
  desktop.http.set(read, () => ({ json: { ...summary, items: [item] } }));
  desktop.http.set("GET " + path + "/diff", () => ({ json: diff }));
  const section = await openWorkspace(desktop);
  await section.getByRole("button", { name: "Diff / Conflicts" }).click();
  const dialog = page.getByRole("dialog");
  const apply = dialog.getByRole("button", { name: "Apply Clean Diff" });
  await expect(apply).toBeEnabled();
  item = { ...origin, candidate_revision: "rev-3" };
  await apply.click();
  await expect(dialog.getByRole("alert")).toContainText("projection has changed");
  await expect(apply).toBeDisabled();
  expect(desktop.requests).not.toContain("POST " + path + "/apply");
});

test("a clean preview must match the post-pull summary and one write may run at a time", async ({ desktop, page }) => {
  let revision = "rev-1";
  desktop.http.set(read, () => ({ json: { ...summary, items: [{ ...origin, candidate_revision: revision }] } }));
  desktop.http.set("GET " + path + "/diff", () => ({ json: diff }));
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const submit = "POST " + path + "/apply";
  desktop.http.set(submit, async () => {
    await pending;
    return { json: { ...diff, applied: true, written_files: 1 } };
  });
  const section = await openWorkspace(desktop);
  const open = section.getByRole("button", { name: "Diff / Conflicts" });
  const dialog = page.getByRole("dialog");
  const apply = dialog.getByRole("button", { name: "Apply Clean Diff" });
  await open.click();
  await expect(dialog).toContainText("projection has changed");
  await expect(apply).toBeDisabled();
  await page.keyboard.press("Escape");
  revision = diff.revision;
  await open.click();
  await expect(apply).toBeEnabled();
  try {
    await apply.evaluate(button => {
      (button as HTMLButtonElement).click();
      (button as HTMLButtonElement).click();
    });
    await expect.poll(() => desktop.requests.filter(key => key === submit).length).toBe(1);
    await page.keyboard.press("Escape");
    await expect(dialog).toBeVisible();
    await expect(apply).toBeDisabled();
  } finally {
    finish();
  }
  await expect(dialog).toBeHidden();
  expect(desktop.requests.filter(key => key === submit)).toHaveLength(1);
});

test("workspace policy survives a federation refresh and saves only its edited fields", async ({ desktop, page }) => {
  test.skip(!connections, "Independent policy needs the 02c connections build and matching test flag.");
  let config = { ...federation.config, projection_sandbox_ttl_secs: 86400 };
  desktop.http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, config } }));
  const writes: unknown[] = [];
  desktop.http.set("PUT /api/v1/federation/config", (_, body) => {
    const patch = JSON.parse(body ?? "{}");
    writes.push(patch);
    config = { ...config, ...patch };
    return { json: config };
  });
  const section = await openWorkspace(desktop);
  await section.locator("summary").filter({ hasText: "Projection policy" }).click();
  const ttl = section.getByLabel("Sandbox Idle TTL (hours)");
  await ttl.fill("2");
  config = { ...config, display_name: "Changed", projection_sandbox_ttl_secs: 43200 };
  const readback = page.waitForResponse(response => response.url().includes("/api/v1/federation/status"));
  desktop.send({ type: "federation_updated" });
  await readback;
  await expect(ttl).toHaveValue("2");
  await section.getByRole("button", { name: "Save policy" }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Save policy" }).click();
  await expect(page.getByRole("alertdialog")).toBeHidden();
  expect(writes).toEqual([{ projection_sandbox_ttl_secs: 7200 }]);
});
