import { expect, test } from "../../shared/desktop";
import { button, feed, openMemory, rows, sg, submit, type OffsetPage } from "../../shared/pr7Scenario";
import type { SearchMode } from "../../../src/components/memory/memoryUtils";

const titlesFor = (page: import("@playwright/test").Page, mode: SearchMode) =>
  rows(page, mode).locator(mode === "touched" ? "span[title]" : ".gm-card-title");
const first = { ids: ["shared", "second"], truncated: true };
const overlap = { ids: ["second", "third"], truncated: false };
const last = { ids: ["fourth"], truncated: false };
const names = (mode: SearchMode, ids: string[]) => ids.map(id => mode === "touched"
  ? "build-" + id + ".ts" : "Local record" + (id === "shared" ? "" : " " + id));

for (const mode of ["recall", "search", "touched"] as const) {
  test(mode + " merges an overlapping offset page once in server order", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop, { offsetPlan: { [mode]: { 0: first, 2: overlap } } }, 900);
    await submit(page, "build", mode);
    const titles = titlesFor(page, mode);
    await expect(titles).toHaveText(names(mode, first.ids));
    const more = button(feed(page), sg.loadMoreResultsBtn);
    await more.click();
    await expect(titles).toHaveText(names(mode, [...first.ids, "third"]));
    await expect(more).toHaveCount(0);
    const [initial, next] = scenario.requests(mode);
    expect(initial.offset).toBe(0);
    expect(next).toEqual({ ...initial, offset: 2 });
    expect(scenario.requests(mode)).toHaveLength(2);
  });

  /** Wave-3 fail-first: the baseline derives the third offset from deduplicated DOM rows. */
  test(mode + " advances by consumed rows after overlap and retains the original time boundary", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop, { offsetPlan: {
      [mode]: { 0: first, 2: { ...overlap, truncated: true }, 4: last },
    } }, 900);
    const now = Date.UTC(2026, 4, 1);
    await page.clock.setFixedTime(now);
    await button(page, sg.timeRange24h).click();
    await submit(page, "build", mode);
    const more = button(feed(page), sg.loadMoreResultsBtn);
    await more.click();
    await expect(rows(page, mode)).toHaveCount(3);
    await page.clock.setFixedTime(now + 5000);
    await more.click();
    await expect.poll(() => scenario.requests(mode).map(q => q.offset)).toEqual([0, 2, 4]);
    await expect(titlesFor(page, mode)).toHaveText(names(mode, [...first.ids, "third", "fourth"]));
    expect(scenario.requests(mode).map(q => q.since)).toEqual(Array(3).fill(now - 86_400_000));
    await expect(more).toHaveCount(0);
  });
}

test("a failed offset read retains its rows and succeeds on the same cursor", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, { offsetPlan: { search: { 0: first, 2: overlap } } });
  await submit(page, "build", "search");
  const more = button(feed(page), sg.loadMoreResultsBtn);
  await expect(more).toBeEnabled();
  scenario.failOnce = { search: 503 };
  await more.click();
  await expect(feed(page).getByRole("alert")).toContainText("search unavailable");
  await expect(rows(page, "search")).toHaveCount(2);
  await more.click();
  await expect(rows(page, "search")).toHaveCount(3);
  await expect(feed(page).getByRole("alert")).toHaveCount(0);
  expect(scenario.requests("search").map(q => q.offset)).toEqual([0, 2, 2]);
  expect(scenario.requests("search")[1]).toEqual(scenario.requests("search")[2]);
});

const pauses: Record<string, OffsetPage> = {
  "cursor-stalled": { ids: ["second"], truncated: true, nextOffset: 2 },
  "identity-uncertain": { ids: [""], truncated: true, nextOffset: 3 },
};

for (const [reason, blocked] of Object.entries(pauses)) {
  /** Wave-3 fail-first: restore the PR7 feed pause status and retry the exact blocked page. */
  test(reason + " pauses without advancing, survives retry 503 and resumes on a valid page", async ({ desktop, page }) => {
    const pages = { 0: first, 2: blocked, 4: last };
    const scenario = await openMemory(desktop, { offsetPlan: { recall: pages } }, 900);
    await submit(page);
    const more = button(feed(page), sg.loadMoreResultsBtn);
    await more.click();
    const paused = feed(page).getByRole("status").filter({ has: button(page, "Retry page") });
    await expect(paused).toBeVisible();
    await expect(paused.locator("span").first()).not.toBeEmpty();
    await expect(more).toHaveCount(0);
    const retry = paused.getByRole("button");
    const before = await rows(page).locator(".gm-card-title").allTextContents();
    expect(before.slice(0, 2)).toEqual(names("recall", first.ids));
    scenario.failOnce = { recall: 503 };
    await retry.click();
    await expect(feed(page).getByRole("alert")).toContainText("recall unavailable");
    await expect(rows(page).locator(".gm-card-title")).toHaveText(before);
    await expect(retry).toBeEnabled();
    pages[2] = { ...overlap, truncated: true, nextOffset: 4 };
    await retry.click();
    await expect(paused).toHaveCount(0);
    await expect(rows(page).filter({ hasText: "Local record third" })).toHaveCount(1);
    await more.click();
    await expect(rows(page).filter({ hasText: "Local record fourth" })).toHaveCount(1);
    await expect(more).toHaveCount(0);
    const calls = scenario.requests("recall");
    expect(calls.map(q => q.offset)).toEqual([0, 2, 2, 2, 4]);
    expect(calls.slice(2, 4)).toEqual([calls[1], calls[1]]);
  });
}
