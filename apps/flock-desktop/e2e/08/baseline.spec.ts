import { operations } from "./operations";
import { test, expect } from "../shared/desktop";
import { visit } from "../shared/navigation";
import { message } from "../../tests/ui/shared/data";
import { tabs } from "../../tests/ui/shared/scenarios";
import { getMessages } from "../../src/i18n";

test("08a desktop boots with synthetic HTTP, native IPC and a single routed WS", async ({ desktop, page }) => {
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  expect(desktop.commands).toEqual(expect.arrayContaining(["get_daemon_urls", "sync_app_preferences"]));
  desktop.send({ type: "message_created", payload: { ...message, id: "live", content: "Live update" } });
  await expect(page.getByText("Live update", { exact: true })).toHaveCount(1);
  expect(desktop.requests).toContain("GET /api/v1/rooms/room-a/messages");
});

test("08a web entry renders without native IPC", async ({ desktop, page }) => {
  await desktop.open({ web: "unlocked" });
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  expect(desktop.commands).toEqual([]);
});

test("08a a manual native update check reads only the controlled IPC result", async ({ desktop, page }) => {
  const labels = getMessages("en").settings.update;
  await desktop.open();
  await visit(page, "settings");
  const previous = desktop.commands.filter(cmd => cmd === "check_app_update").length;
  await page.getByRole("button", { name: labels.checkBtn }).click();
  await expect(page.getByText(labels.upToDateBadge, { exact: true })).toBeVisible();
  expect(desktop.commands.filter(cmd => cmd === "check_app_update").length).toBeGreaterThan(previous);
  expect(desktop.commands).not.toContain("download_and_install_update");
});

test("08a ten-page baseline, zh-CN graphite light 900x620", async ({ desktop, page }, info) => {
  await desktop.open({ preferences: { locale: "zh-CN" } });
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  for (const tab of tabs) {
    await test.step(tab, async () => {
      await visit(page, tab);
      await expect(page.locator("main")).not.toBeEmpty();
      await expect(page.locator('aside [aria-current="page"]')).toHaveCount(1);
      await expect(page.locator('aside [aria-current="page"]')).toContainText(getMessages("zh-CN").app.tabs[tab].nav);
      if (tab === "logs") {
        if (operations) {
          const list = page.getByRole("main").getByRole("listbox");
          await expect(page.locator(".logs-row")).toHaveCount(0);
          await expect(list.locator("#log-row-log-12")).toBeVisible();
          const ids = () => list.getByRole("option").evaluateAll(nodes => nodes.map(node => node.id));
          const start = await ids();
          await list.press("End");
          await expect(list.locator("#log-row-log-1")).toBeInViewport();
          const all = new Set([...start, ...await ids()]);
          expect(all).toEqual(new Set(Array.from({ length: 12 }, (_, i) => "log-row-log-" + (i + 1))));
          await list.press("Home");
          await expect(list.locator("#log-row-log-12")).toBeInViewport();
        } else {
          await expect(page.locator(".logs-row")).toHaveCount(12);
        }
      }
      await page.screenshot({ path: info.outputPath(tab + ".png"), animations: "disabled" });
    });
  }
  expect(desktop.sockets.size).toBe(1);
  expect(desktop.socketOpens).toBe(1);
});
