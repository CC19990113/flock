import { expect, test } from "../../shared/desktop";
import { bySource, gate, graphPath, initialSetup, openMemory, per_source, progress, rows, sg, wizard } from "../../shared/pr7Scenario";
import { SOURCES } from "../../../src/components/memory/memoryUtils";

const canonical = ["dsh", "antigravity", "chatgpt", "claude", "grok", "codebuddy", "zcode", "qoder", "kimi", "flock_rooms"];
const labels = SOURCES.map(source => sg.sources[source]);

for (const width of [1440, 760]) {
  test("all ten source labels, totals and dashboard distribution at " + width, async ({ desktop, page }) => {
    expect(SOURCES).toEqual(canonical);
    expect(bySource().map(row => row.source)).toEqual(canonical);
    expect(per_source().map(row => row.source)).toEqual(canonical);
    await openMemory(desktop, {}, width);
    const chips = page.locator(".gm-source-chip");
    await expect(chips).toHaveCount(11);
    await expect(chips.first()).toContainText(sg.sourceChipAll);
    await expect(chips.locator(".gm-source-chip-count")).toHaveText(["110", ...bySource().map(row => String(row.sessions))]);
    const dist = page.locator(".gm-dist-row");
    await expect(dist).toHaveCount(10);
    await expect(dist.locator(".gm-dist-name")).toHaveText(labels);
    await expect(dist.locator(".gm-dist-num")).toHaveText(bySource().map(row => row.sessions + " · " + row.digests));
    for (const [index, label] of labels.entries()) {
      const chip = chips.nth(index + 1);
      await expect(chip).toBeVisible();
      await expect(chip.getByText(label, { exact: true })).toHaveCount(1);
      if (width === 1440) await expect(dist.nth(index)).toBeVisible();
    }
    // At the narrow breakpoint the inspector is replaced by the source strip.
    if (width === 760) await expect(page.locator(".gm-inspector-pane")).toBeHidden();
    expect(await page.locator(".gm-source-strip").evaluate(strip => {
      const box = strip.getBoundingClientRect();
      return strip.scrollWidth <= strip.clientWidth + 1 && Array.from(strip.children).every(chip => {
        const r = chip.getBoundingClientRect();
        return r.left >= box.left - 1 && r.right <= box.right + 1 && r.width > 0 && r.height > 0;
      });
    })).toBe(true);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1)).toBe(true);
  });
}

test("each canonical source filters timeline, dropdown and dashboard together", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await expect(rows(page, "timeline")).toBeVisible();
  const dropdown = page.getByRole("combobox", { name: sg.sourceLabel, exact: true });
  await dropdown.click();
  await expect(page.getByRole("option")).toHaveText([sg.sourceAll, ...labels]);
  await page.keyboard.press("Escape");
  for (const [index, source] of SOURCES.entries()) {
    const label = sg.sources[source];
    await page.locator(".gm-source-chip").nth(index + 1).click();
    await expect(page.locator(".gm-dist-row.active .gm-dist-name")).toHaveText(label);
    await expect(dropdown).toContainText(label);
    await expect(rows(page, "timeline").locator(".gm-card-title-group .pill")).toHaveText(label);
    expect(scenario.requests("timeline").at(-1)?.source).toBe(source);
  }
  await page.locator(".gm-dist-row.active").click();
  await expect(dropdown).toContainText(sg.sourceAll);
  await expect(page.locator(".gm-source-chip.active")).toContainText(sg.sourceChipAll);
  await expect.poll(() => scenario.requests("timeline").at(-1)?.source).toBeUndefined();
});

test("760px sync orbit keeps all ten labeled nodes and counts inside the SVG", async ({ desktop, page }) => {
  const run = progress("run-1");
  await page.setViewportSize({ width: 760, height: 900 });
  const hold = gate();
  desktop.http.set("GET " + graphPath + "/setup", async () => {
    await hold.wait;
    return { json: { ...initialSetup, syncing: true, progress: run } };
  });
  desktop.http.set("GET " + graphPath + "/sync-status", () => ({ json: { syncing: true, progress: run } }));
  try { await desktop.open(); } finally { hold.release(); }
  const dialog = page.getByRole("dialog");
  const orbit = dialog.locator(".sg-orbit-stage").getByRole("img", { name: wizard.syncingTitle });
  await expect(orbit).toBeVisible();
  const nodes = orbit.locator("g[transform]").filter({ has: page.locator("rect") });
  await expect(nodes).toHaveCount(10);
  await expect(nodes.locator("text:first-of-type")).toHaveText([
    "DSH", "Antigravity", "ChatGPT", "Claude", "Grok Build", "CodeBuddy CN", "ZCode", "Qoder", "Kimi Code", "Rooms",
  ]);
  await expect(nodes.locator("text.mono")).toHaveText(run.per_source.map(s => s.processed + "/" + s.discovered));
  await expect(dialog.locator(".sg-per-source-row")).toHaveCount(10);
  expect(await nodes.evaluateAll(groups => groups.every(group => {
    const rect = group.getBoundingClientRect();
    const svg = group.closest("svg")!.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && rect.left >= svg.left - 1 && rect.right <= svg.right + 1
      && rect.top >= svg.top - 1 && rect.bottom <= svg.bottom + 1 && rect.left >= 0 && rect.right <= innerWidth + 1;
  }))).toBe(true);
  expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
});
