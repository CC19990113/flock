import { expect, test } from "../../shared/desktop";
import { button, choose, feed, input, modeButton, openMemory, pane, rows, sg, submit } from "../../shared/pr7Scenario";

const basic = { node: "local", query: "build", offset: 0 };
const expected = {
  recall: { ...basic, operation: "recall", limit: 20 },
  search: { ...basic, operation: "search", limit: 40, dedupe_by_session: true },
  touched: { ...basic, operation: "touched", limit: 30 },
};

for (const mode of ["recall", "search", "touched"] as const) {
  test(mode + " trims the draft and sends only mode-specific fields", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop);
    await submit(page, "  build  ", mode);
    await expect(rows(page, mode)).toHaveCount(1);
    expect(scenario.requests(mode)).toEqual([expected[mode]]);
    if (mode === "search") await expect(rows(page, mode).locator("mark")).toHaveText("build");
    if (mode === "recall") await expect(rows(page)).toContainText("Local build digest");
    if (mode === "touched") {
      await expect(rows(page, mode).locator(".gm-trail-path")).toHaveText("/demo/build-shared.ts");
      await rows(page, mode).locator(".gm-trail-sessions button").click();
      await expect(pane(page)).toContainText("Session opening");
      expect(scenario.requests("session")).toEqual([
        { operation: "session", session_id: "shared", start_seq: 0, fold_tools: true, max_chars: 12000 },
      ]);
    }
  });
}

test("timeline opens a whole session without an anchor", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await expect(rows(page, "timeline")).toContainText("Local record");
  expect(scenario.requests("timeline").at(-1)).toEqual({ operation: "timeline", limit: 24, offset: 0, node: "local" });
  await rows(page, "timeline").click();
  await expect(pane(page).locator(".gm-transcript")).toContainText("Session opening");
  expect(scenario.requests("session")).toEqual([
    { operation: "session", session_id: "shared", start_seq: 0, fold_tools: true, max_chars: 12000 },
  ]);
});

test("File Trail accepts a blank query without sending an empty string", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await modeButton(page, "touched");
  await expect(input(page)).toHaveAttribute("placeholder", sg.touchedSearchPlaceholder);
  await expect(rows(page, "touched")).toContainText("trail-shared.ts");
  expect(scenario.requests("touched")).toEqual([{ operation: "touched", node: "local", limit: 30, offset: 0 }]);
});

test("source, workspace, 24h and Errors-only compose and Reset clears all four", async ({ desktop, page }) => {
  const now = Date.UTC(2026, 5, 1);
  await page.clock.setFixedTime(now);
  const scenario = await openMemory(desktop);
  await choose(page, sg.sourceLabel, sg.sources.kimi);
  await choose(page, sg.workspaceLabel, "other (2)");
  await button(page, sg.timeRange24h).click();
  await input(page).fill("build");
  await button(page, sg.errorsOnlyToggle).click();
  await expect(rows(page)).toContainText(sg.sources.kimi);
  await expect(rows(page).locator(".gm-ws-tag")).toHaveAttribute("title", "/other");
  expect(scenario.requests("recall")).toEqual([{
    ...expected.recall, source: "kimi", workspace: "/other", since: now - 86_400_000, has_errors: true,
  }]);
  await button(page, sg.clearFiltersBtn).click();
  await expect(rows(page)).toContainText(sg.sources.claude);
  await expect(button(page, sg.errorsOnlyToggle)).toHaveAttribute("aria-pressed", "false");
  await expect(button(page, sg.clearFiltersBtn)).toHaveCount(0);
  expect(scenario.requests("recall").at(-1)).toEqual(expected.recall);
});

test("blank Errors-only uses the error query and Reset restores timeline", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await button(page, sg.errorsOnlyToggle).click();
  await expect(rows(page)).toContainText("error failed 报错");
  expect(scenario.requests("recall")).toEqual([{ ...expected.recall, query: "error failed 报错", has_errors: true }]);
  await button(page, sg.clearFiltersBtn).click();
  await expect(rows(page, "timeline")).toBeVisible();
  await expect(input(page)).toHaveValue("");
});

test("role is a search-only kinds filter and can be reset", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await submit(page, "build", "search");
  const roles = page.getByRole("group", { name: sg.roleFilterLabel });
  await button(roles, sg.entryKinds.tool).click();
  await expect(rows(page, "search").locator(".gm-card-foot")).toContainText(sg.entryKinds.tool);
  await button(page, sg.clearFiltersBtn).click();
  await expect(rows(page, "search").locator(".gm-card-foot")).toContainText(sg.entryKinds.assistant);
  expect(scenario.requests("search")).toEqual([expected.search, { ...expected.search, kinds: ["tool"] }, expected.search]);
  await modeButton(page, "recall");
  await expect(rows(page)).toBeVisible();
  expect(scenario.requests("recall")).toEqual([expected.recall]);
});

for (const mode of ["recall", "search"] as const) {
  test(mode + " renders Chinese, markup and punctuation as literal text", async ({ desktop, page }) => {
    const term = '中文 <em>示例</em> & "构建" + (a.*)?';
    const scenario = await openMemory(desktop);
    await submit(page, term, mode);
    const text = rows(page, mode).locator(mode === "recall" ? ".gm-digest-plain" : ".gm-hit-snippet");
    await expect(text).toContainText(term);
    await expect(text.locator("em")).toHaveCount(0);
    expect(scenario.requests(mode)).toEqual([{ ...expected[mode], query: term }]);
  });
}

test("server order wins over score and only four real file chips plus overflow are shown", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, {
    files: ["/dev/null", "/demo/a.ts", "/demo/b.ts", "/demo/c.ts", "/demo/d.ts", "/demo/e.ts"],
    offsetPlan: { recall: { 0: { ids: ["shared", "second"], truncated: false } } },
  });
  await submit(page);
  const cards = rows(page);
  await expect(cards.locator(".gm-card-title")).toHaveText(["Local record", "Local record second"]);
  await expect(cards.locator(".gm-score-pill")).toHaveText(["0.1000", "0.2000"]);
  await expect(cards.first().locator(".gm-file-chip")).toHaveText(["a.ts", "b.ts", "c.ts", "d.ts", "+1"]);
  await expect(cards.first().locator(".gm-file-more")).toHaveAttribute("title", "/demo/e.ts");
  await expect(feed(page).locator('[title*="/dev/null"]')).toHaveCount(0);
  await cards.first().locator(".gm-file-chip.clickable").first().click();
  await expect(rows(page, "touched")).toBeVisible();
  expect(scenario.requests("touched")).toEqual([{ ...expected.touched, query: "a.ts" }]);
});
