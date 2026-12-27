import type { Page } from "@playwright/test";
import { expect, test, type Desktop } from "../../shared/desktop";
import { visit } from "../../shared/navigation";
import { mutation, overview, skill } from "../../../tests/ui/07/K1/cases";

const path = "/api/v1/skills";
const writes = (desktop: Desktop) => desktop.requests.filter(key => /^(POST|PUT|DELETE) \/api\/v1\/skills/.test(key));
const dialog = (page: Page) => page.getByRole("dialog").last();

async function start(desktop: Desktop, page: Page) {
  await page.setViewportSize({ width: 1180, height: 780 });
  desktop.http.set("GET " + path + "/overview", () => ({ json: overview }));
  await desktop.open();
  await visit(page, "skills");
  await expect(page.getByRole("button", { name: "New Skill", exact: true })).toBeEnabled();
}

async function submitTwice(page: Page, name: string) {
  const confirm = dialog(page).getByRole("button", { name, exact: true });
  await expect(confirm).toBeEnabled();
  await confirm.evaluate(element => {
    (element as HTMLButtonElement).click();
    (element as HTMLButtonElement).click();
  });
}

// Also runs on rollback builds. Both entrances must be protected.
test("Skills cancels editor and import reviews without writing and returns to the trigger", async ({ desktop, page }) => {
  await start(desktop, page);
  const create = page.getByRole("button", { name: "New Skill", exact: true });
  await create.focus();
  await create.press("Enter");
  await dialog(page).getByLabel("Skill ID", { exact: true }).fill("draft");
  await dialog(page).getByLabel("SKILL.md Content").fill("# In progress");
  await dialog(page).getByRole("button", { name: "Save Skill" }).click();
  await expect(dialog(page)).toContainText("Pending confirmation");
  await page.keyboard.press("Escape");
  await expect(dialog(page).getByLabel("SKILL.md Content")).toHaveValue("# In progress");
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await expect(create).toBeFocused();

  await page.getByRole("button", { name: "Import Folder / .zip" }).click();
  await dialog(page).getByLabel("Local Folder or .zip Path").fill("/mock/demo.zip");
  await dialog(page).getByRole("button", { name: "Import Skill" }).click();
  await expect(dialog(page)).toContainText("/mock/demo.zip");
  await dialog(page).getByRole("button", { name: "Cancel" }).click();
  await expect(dialog(page).getByLabel("Local Folder or .zip Path")).toHaveValue("/mock/demo.zip");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(writes(desktop)).toEqual([]);
});

test.describe("K1 Skills catalog", () => {
  test.skip(process.env.VITE_FLOCK_UI_OPERATIONS !== "1", "Pending the 02c operations build and matching flag");

  test("late editor response cannot populate another draft", async ({ desktop, page }) => {
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    desktop.http.set("GET " + path + "/alpha/content", async () => {
      await pending;
      return { json: { id: skill.id, content: "Old skill" } };
    });
    await start(desktop, page);
    await page.getByRole("button", { name: "View / Edit SKILL.md" }).click();
    await expect(dialog(page)).toContainText("Loading SKILL.md");
    await expect.poll(() => desktop.requests.includes("GET " + path + "/alpha/content")).toBe(true);
    await page.keyboard.press("Escape");
    await page.getByRole("button", { name: "New Skill", exact: true }).click();
    const field = dialog(page).getByLabel("SKILL.md Content");
    await field.fill("# Different skill");
    const completed = page.waitForResponse(response => response.url().endsWith("/alpha/content"));
    finish();
    await (await completed).finished();
    await expect(field).toHaveValue("# Different skill");
    expect(writes(desktop)).toEqual([]);
  });

  test("a failed save preserves the edited text and requires another explicit review", async ({ desktop, page }) => {
    desktop.http.set("GET " + path + "/alpha/content", () => ({ json: { id: "alpha", content: "# Original" } }));
    desktop.http.set("POST " + path, () => ({ status: 500, json: { error: "fixture write failure" } }));
    await start(desktop, page);
    await page.getByRole("button", { name: "View / Edit SKILL.md" }).click();
    const field = dialog(page).getByLabel("SKILL.md Content");
    await expect(field).toHaveValue("# Original");
    await field.fill("# Keep this draft");
    await dialog(page).getByRole("button", { name: "Save Skill" }).click();
    await expect(dialog(page)).toContainText("Pending confirmation");
    await submitTwice(page, "Save Skill");
    await expect(dialog(page)).toContainText("Operation failed");
    await page.keyboard.press("Escape");
    await expect(field).toHaveValue("# Keep this draft");
    await expect(dialog(page).getByRole("button", { name: "Save Skill" })).toBeEnabled();
    expect(writes(desktop)).toEqual(["POST " + path]);
  });

  test("import submits one frozen path, override and peer selection", async ({ desktop, page }) => {
    const calls: unknown[] = [];
    desktop.http.set("POST " + path + "/import", (_, body) => {
      calls.push(JSON.parse(body!));
      return { json: skill };
    });
    await start(desktop, page);
    await page.getByRole("button", { name: "Import Folder / .zip" }).click();
    await dialog(page).getByLabel("Local Folder or .zip Path").fill("  /mock/alpha.zip  ");
    await dialog(page).getByLabel("Skill ID Override").fill(" alpha ");
    const peers = dialog(page).locator('button[aria-pressed="true"]');
    const before = await peers.count();
    await peers.first().click();
    await dialog(page).getByRole("button", { name: "Import Skill" }).click();
    await expect(dialog(page)).toContainText("/mock/alpha.zip");
    expect(calls).toHaveLength(0);
    await submitTwice(page, "Import Skill");
    await expect(dialog(page)).toContainText("Completed");
    expect(calls).toEqual([{ id: "alpha", source_path: "/mock/alpha.zip", enabled_peers: expect.any(Array) }]);
    expect((calls[0] as { enabled_peers: string[] }).enabled_peers).toHaveLength(before - 1);
  });

  test("adoption requires a fresh preview after changing the source", async ({ desktop, page }) => {
    const calls: Record<string, unknown>[] = [];
    desktop.http.set("POST " + path + "/adopt", (_, body) => {
      const request = JSON.parse(body!);
      calls.push(request);
      return { json: mutation(request) };
    });
    await start(desktop, page);
    await page.locator('[data-asset-key="skill:discovered:beta"]').click();
    await page.getByRole("button", { name: "Adopt & Take Over" }).click();
    await dialog(page).getByRole("button", { name: "Preview Dry-Run Diff" }).click();
    await expect(dialog(page)).toContainText("/mock/change");
    await dialog(page).getByRole("button", { name: "Cancel" }).click();
    await dialog(page).locator('input[value="custom:Atlas"]').check();
    await expect(page.getByRole("button", { name: "Confirm Adopt & Take Over" })).toHaveCount(0);
    await dialog(page).getByRole("button", { name: "Preview Dry-Run Diff" }).click();
    await expect(dialog(page)).toContainText("custom:Atlas");
    await submitTwice(page, "Confirm Adopt & Take Over");
    await expect(dialog(page)).toContainText("Skill updated");
    expect(calls).toEqual([
      { ...calls[1], source_harness: "claude" },
      { skill_id: "beta", source_harness: "custom:Atlas", enabled_peers: ["claude"], take_over_harnesses: ["claude"], dry_run: true },
      { ...calls[1], dry_run: false },
    ]);
  });

  for (const [name, id] of [["Rollback", "alpha"], ["Global Rollback", null]] as const) {
    test(name + " shows the file plan, cancels and then applies exactly once", async ({ desktop, page }) => {
      const calls: unknown[] = [];
      desktop.http.set("POST " + path + "/rollback", (_, body) => {
        const request = JSON.parse(body!);
        calls.push(request);
        return { json: mutation(request) };
      });
      await start(desktop, page);
      const rollback = page.getByRole("button", { name, exact: true });
      await rollback.click();
      await expect(dialog(page)).toContainText("Replace link");
      await page.keyboard.press("Escape");
      await expect(rollback).toBeFocused();
      expect(calls).toEqual([{ skill_id: id, dry_run: true }]);
      await rollback.press("Enter");
      await submitTwice(page, "Confirm Rollback");
      await expect(dialog(page)).toContainText("Skill updated");
      expect(calls).toEqual([true, true, false].map(dry_run => ({ skill_id: id, dry_run })));
    });
  }

  test("a damaged refresh keeps the last rows read-only until a successful retry", async ({ desktop, page }) => {
    await start(desktop, page);
    const row = page.locator('[data-asset-key="skill:managed:alpha"]');
    await expect(row).toBeVisible();
    desktop.http.set("GET " + path + "/overview", () => ({ json: { managed: [] } }));
    await page.getByRole("button", { name: "Refresh / Scan" }).click();
    await expect(page.getByRole("alert")).toContainText("invalid skill data");
    await expect(row).toBeVisible();
    await expect(page.getByRole("button", { name: "Delete", exact: true })).toBeDisabled();
    desktop.http.set("GET " + path + "/overview", () => ({ json: overview }));
    await page.getByRole("alert").getByRole("button").click();
    await expect(page.getByRole("button", { name: "Delete", exact: true })).toBeEnabled();
    expect(writes(desktop)).toEqual([]);
  });
});
