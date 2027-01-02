import { expect, test } from "../../shared/desktop";
import { settle } from "../../shared/navigation";
import { app, button, choose, feed, inspect, openMemory, pane, rows, sg, sourceStrip, submit } from "../../shared/pr7Scenario";

for (const operation of ["recall", "search", "touched"] as const) {
  test(operation + " exposes a 503 and retries the identical query", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop, { failOnce: { [operation]: 503 } });
    await submit(page, "build", operation);
    const error = feed(page).getByRole("alert");
    await expect(error).toContainText(operation + " unavailable");
    await expect(rows(page, operation)).toHaveCount(0);
    await page.locator(".gm-submit-btn").click();
    await expect(rows(page, operation)).toHaveCount(1);
    await expect(error).toHaveCount(0);
    const requests = scenario.requests(operation);
    expect(requests).toHaveLength(2);
    expect(requests[1]).toEqual(requests[0]);
  });
}

test("timeline 503 can be retried by returning to the original source", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, { faults: { timeline: 503 } });
  await expect.poll(() => scenario.requests("timeline").length).toBeGreaterThan(0);
  await expect(feed(page).getByRole("alert")).toBeVisible();
  delete scenario.faults.timeline;
  await choose(page, sg.sourceLabel, sg.sources.kimi);
  await expect(rows(page, "timeline")).toContainText(sg.sources.kimi);
  await button(page, sg.clearFiltersBtn).click();
  await expect(rows(page, "timeline")).toContainText(sg.sources.claude);
  expect(scenario.requests("timeline").at(-1)).toEqual(scenario.requests("timeline")[0]);
  expect(scenario.exchanges.filter(x => x.operation === "timeline").map(x => x.response?.status))
    .toEqual(expect.arrayContaining([503, 200]));
});

/** Wave-3 fail-first: a failed timeline currently looks identical to an empty index. */
test("timeline failure offers a direct retry and keeps filters", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await expect(rows(page, "timeline")).toBeVisible();
  scenario.failOnce = { timeline: 503 };
  await choose(page, sg.sourceLabel, sg.sources.kimi);
  await expect(feed(page)).toContainText("timeline unavailable");
  await button(feed(page), app.retry).click();
  await expect(rows(page, "timeline")).toContainText(sg.sources.kimi);
  const last = scenario.requests("timeline").slice(-2);
  expect(last[0].source).toBe("kimi");
  expect(last[1]).toEqual(last[0]);
});

test("status 503 leaves navigation usable and a new node loads fresh metadata", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, { faults: { status: 503 } });
  const status = () => scenario.exchanges.filter(x => x.operation === "status");
  await expect.poll(() => status().at(-1)?.response?.status).toBe(503);
  await expect(page.locator(".gm-command-deck")).toContainText("Index status unknown");
  delete scenario.faults.status;
  await choose(page, sg.nodeLabel, "East lab (east)");
  await expect(rows(page, "timeline")).toContainText("East lab record");
  expect(status().at(-1)?.response?.status).toBe(200);
  expect(new URL(status().at(-1)!.url).searchParams.get("node")).toBe("east");
  await expect(sourceStrip(page).getByRole("button")).toHaveCount(12);
});

test("a disconnected desktop locks writes and reconnect never replays them", async ({ desktop, page }) => {
  await page.clock.install();
  const scenario = await inspect(desktop);
  const deck = page.locator(".gm-command-deck");
  const reindex = deck.getByTitle(sg.reindexBtn, { exact: true });
  const setup = deck.getByTitle(sg.setupSourcesBtn, { exact: true });
  await reindex.click();
  await expect(deck.getByRole("status")).toBeVisible();
  await expect(reindex).toBeEnabled();
  const before = desktop.socketOpens;
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));
  await desktop.disconnect();
  await expect(reindex).toBeDisabled();
  await expect(setup).toBeDisabled();
  await expect(page.locator(".gm-submit-btn")).toBeDisabled();
  await reindex.evaluate(el => (el as HTMLButtonElement).click());
  await page.clock.fastForward(1100);
  await page.clock.resume();
  await expect.poll(() => desktop.socketOpens).toBe(before + 1);
  await expect(reindex).toBeEnabled();
  await expect(setup).toBeEnabled();
  await settle(page);
  expect(scenario.requests("index")).toHaveLength(1);
  expect(scenario.sent).toEqual([]);
  expect(desktop.peakSockets).toBe(1);
});

/** Wave-3 fail-first: the share dialog must also lock its write while the socket is down. */
test("an open send draft cannot be posted offline or auto-sent on reconnect", async ({ desktop, page }) => {
  await page.clock.install();
  const scenario = await inspect(desktop);
  await button(rows(page), sg.sendToCollabBtn).click();
  const dialog = page.getByRole("dialog", { name: sg.sendDialogTitle });
  const send = button(dialog, sg.sendSubmitBtn);
  await dialog.locator("textarea").fill("Keep draft");
  await expect(send).toBeEnabled();
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));
  await desktop.disconnect();
  await expect(page.locator(".gm-submit-btn")).toBeDisabled();
  await expect(send).toBeDisabled();
  await page.clock.fastForward(1100);
  await page.clock.resume();
  await expect(page.locator(".gm-submit-btn")).toBeEnabled();
  await expect(send).toBeEnabled();
  await expect(dialog.locator("textarea")).toHaveValue("Keep draft");
  expect(scenario.sent).toHaveLength(0);
});

test("session 503 retries the selected anchor", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, { failOnce: { session: 503 } });
  await submit(page);
  const error = pane(page).locator(".gm-inspector-error");
  await expect(error).toContainText("session unavailable");
  await button(error, app.retry).click();
  await expect(pane(page).getByRole("tabpanel")).toContainText("Local anchor");
  await expect(error).toHaveCount(0);
  const requests = scenario.requests("session");
  expect(requests).toHaveLength(2);
  expect(requests[1]).toEqual(requests[0]);
});

for (const earlier of [true, false]) {
  test((earlier ? "earlier" : "later") + " window retains rows and cursor through 503", async ({ desktop, page }) => {
    const scenario = await inspect(desktop);
    const inspector = pane(page);
    const pager = inspector.locator(earlier ? ".gm-inspector-top-pager button" : ".gm-inspector-footer button");
    scenario.failOnce = { session: 503 };
    await pager.click();
    await expect(inspector.locator(".gm-inspector-error")).toContainText("session unavailable");
    await expect(inspector.locator(".gm-msg").getByText(/^#\d+$/)).toHaveText(["#10", "#11", "#12"]);
    await pager.click();
    await expect(inspector.locator(".gm-msg").getByText(/^#\d+$/)).toHaveText(earlier
      ? ["#8", "#9", "#10", "#11", "#12"] : ["#10", "#11", "#12", "#13", "#14"]);
    await expect(inspector.locator(".gm-inspector-error")).toHaveCount(0);
    const requests = scenario.requests("session");
    expect(requests).toHaveLength(3);
    expect(requests[1]).toEqual(requests[2]);
    expect(earlier ? requests[2].before_seq : requests[2].start_seq).toBe(earlier ? 9 : 13);
  });
}

test("event 503 leaves the rest of the window readable and retries only the event", async ({ desktop, page }) => {
  const scenario = await inspect(desktop, { failOnce: { event: 503 } });
  const inspector = pane(page);
  await button(inspector, sg.expandToolBtn).click();
  await expect(inspector.getByRole("alert")).toContainText("event unavailable");
  await expect(inspector).toContainText("Local anchor");
  await button(inspector, app.retry).click();
  await expect(inspector.locator(".gm-raw-pre")).toContainText("demo");
  expect(scenario.requests("event")).toHaveLength(2);
  expect(scenario.requests("session")).toHaveLength(1);
});
