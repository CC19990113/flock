import { operations, pushAfterPaging } from "./operations";
import { getMessages } from "../../src/i18n";
import { command, commandPage, message } from "../../tests/ui/shared/data";
import { test, expect } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";

const t = getMessages("en");

// Mark only the final product assertion, never navigation, transport, or preconditions.
// Strict mode makes each open defect an ordinary failure with a trace.
function known(owner: string, defect: string) {
  test.info().annotations.push({ type: "owner", description: owner });
  test.fail(process.env.FLOCK_UI_STRICT !== "1", owner + " " + defect);
}

test("02a refresh error must preserve the last room message", async ({ desktop, page }) => {
  await desktop.open();
  const text = page.getByText(message.content, { exact: true });
  await expect(text).toBeVisible();
  await page.locator(".metric-pill-btn").click();
  const path = "/api/v1/rooms/room-a/messages";
  desktop.http.set("GET " + path, () => ({ status: 500, json: { error: "fixture" } }));
  const failure = page.waitForResponse(r => new URL(r.url()).pathname === path && r.status() === 500);
  await page.getByRole("button", { name: t.app.queueRefresh, exact: true }).click();
  await (await failure).finished();
  await settle(page);
  expect(desktop.errors).toEqual([]);
  await expect(text).toBeVisible();
  await expect(page.getByRole("status").filter({ hasText: /out of date.*Messages/i })).toBeVisible();
});

test("05b Escape must close a hub dialog and focus its trigger", async ({ desktop, page }) => {
  await desktop.open();
  await visit(page, "federation");
  await page.getByRole("tab", { name: t.federation.tabAdvanced }).click();
  const trigger = page.getByRole("button", { name: t.federation.addManualHubBtn });
  await trigger.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  await dialog.getByRole("textbox").first().focus();
  await page.keyboard.press("Escape");
  await settle(page);
  const result = {
    closed: await dialog.isHidden(),
    focused: await trigger.evaluate(el => el === document.activeElement),
  };
  expect(desktop.errors).toEqual([]);
  known("05b", "handwritten dialog does not handle Escape or restore focus");
  expect(result).toEqual({ closed: true, focused: true });
});

test("07c ArrowRight must focus the adjacent logs tab", async ({ desktop, page }) => {
  await desktop.open();
  await visit(page, "logs");
  const tabs = page.getByRole("tab");
  await expect(tabs).toHaveCount(2);
  await tabs.first().press("ArrowRight");
  await settle(page);
  const focused = await tabs.last().evaluate(el => el === document.activeElement);
  expect(desktop.errors).toEqual([]);
  if (!operations) known("07c", "log tablist lacks arrow-key navigation");
  expect(focused).toBe(true);
});

test("07c live delivery must preserve the selected oldest of 600 logs", async ({ desktop, page }) => {
  desktop.http.set("GET /api/v1/logs/commands", url => ({ json: commandPage(url.searchParams, 600) }));
  await desktop.open();
  await visit(page, "logs");
  if (operations) return pushAfterPaging(page, desktop);
  const more = page.locator(".logs-load-more button");
  for (const seq of [401, 201]) {
    await expect(page.locator(".logs-row").last()).toContainText("#" + seq);
    await more.click();
  }
  const oldest = page.locator(".logs-row-cmd").filter({ hasText: /#1$/ });
  await oldest.click();
  const selected = page.locator(".logs-detail-cmd");
  await expect(selected).toContainText("#1");
  desktop.send({ type: "command_logged", payload: command(601) });
  await expect(page.locator(".logs-row").first()).toContainText("#601");
  await settle(page);
  const selectedCommand = await selected.innerText();
  expect(desktop.errors).toEqual([]);
  known("07c", "500-entry truncation discards the selected history item");
  expect(selectedCommand).toMatch(/#1\b/);
});
