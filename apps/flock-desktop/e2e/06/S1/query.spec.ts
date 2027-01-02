import { test, expect, type Desktop } from "../../shared/desktop";
import { button, mockMemoryShell, openMemoryPanel, sg } from "../../shared/pr7Scenario";
import { raw, recall, warning, west, windowPage } from "../../../tests/ui/06/S1/cases";
import type { SessionGraphQueryRequest } from "../../../src/types";

const endpoint = "POST /api/v1/sessiongraph/query";

async function openQuery(desktop: Desktop, read: (request: SessionGraphQueryRequest) => unknown) {
  const { page } = desktop;
  mockMemoryShell(desktop);
  const defaultRead = desktop.http.get(endpoint)!;
  desktop.http.set(endpoint, async (url, body) => {
    const request: SessionGraphQueryRequest = JSON.parse(body ?? "{}");
    if (request.operation === "workspaces") return defaultRead(url, body);
    return { json: await read(request) };
  });
  await desktop.open({ preferences: { locale: "en" } });
  await openMemoryPanel(page);
  const main = page.locator("[data-query-layout]");
  await main.getByRole("combobox", { name: sg.nodeLabel, exact: true }).click();
  await page.getByRole("option", { name: sg.nodeAll }).click();
  await main.getByPlaceholder(sg.searchPlaceholder).fill("build");
  await main.getByRole("button", { name: sg.searchBtn, exact: true }).click();
  return main.locator("[data-query-row]");
}

test.describe("SessionGraph query workspace", () => {
  test.skip((process.env.VITE_FLOCK_UI_SHELL ?? "1") !== "1" ||
    (process.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1", "Requires the grouped shell and query page");

  test("keyboard signals, node-bound preview, collapse during read and return focus", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 1180, height: 720 });
    const reads: string[] = [];
    let release!: () => void;
    const delayed = new Promise<void>(resolve => { release = resolve; });
    const rows = await openQuery(desktop, async request => {
      if (request.operation === "recall") {
        return { ...recall, truncated: false, degraded: true, remoteErrors: [warning] };
      }
      if (request.operation !== "session") throw new Error("Unexpected read");
      reads.push(request.node!);
      if (request.node === west.nodeId) {
        await delayed;
        return { ...windowPage, nodeId: "hub-w", peerPrefix: "west" };
      }
      return windowPage;
    });
    await expect(page.locator('[data-query-layout="drawer"]')).toBeVisible();
    await expect(rows).toHaveCount(2);
    await expect(page.getByText(sg.degradedBadge)).toBeVisible();
    await expect(page.getByText(/South.*timeout/)).toBeVisible();
    const signals = rows.first().locator("summary");
    await signals.focus();
    await signals.press("Enter");
    await expect(rows.first().getByText(/Vector similarity.*Unavailable/)).toBeVisible();
    const trigger = rows.nth(1).locator("[data-anchor-trigger]");
    await trigger.click();
    const dialog = page.getByRole("dialog").filter({ has: page.locator("[data-query-preview]") });
    await expect(dialog.getByText(sg.loadingWindow)).toBeVisible();
    await expect.poll(() => reads).toEqual(["hub-w"]);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(trigger).toBeFocused();
    const late = page.waitForResponse(response => response.url().endsWith("/sessiongraph/query") &&
      response.request().postDataJSON().node === "hub-w");
    release();
    await late;
    await rows.first().locator("[data-anchor-trigger]").click();
    await expect(dialog.getByText("running", { exact: true })).toBeVisible();
    await expect(dialog.getByText("hub-e", { exact: false })).toBeVisible();
    expect(reads).toEqual(["hub-w", "hub-e"]);
  });

  test("restores a selected result on return without replaying raw event reads", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 1500, height: 800 });
    const reads: SessionGraphQueryRequest[] = [];
    const rows = await openQuery(desktop, request => {
      reads.push(request);
      if (request.operation === "recall") return recall;
      if (request.operation === "session") return windowPage;
      if (request.operation === "event") return raw;
      throw new Error("Unexpected read");
    });
    await rows.first().locator("[data-anchor-trigger]").click();
    const inspector = page.locator("[data-query-preview]");
    await inspector.getByRole("button", { name: sg.expandToolBtn }).click();
    await expect(inspector.locator("code")).toContainText("command");
    await button(page, "Close settings").click();
    await expect(inspector).toHaveCount(0);
    await openMemoryPanel(page);
    await expect(page.getByPlaceholder(sg.searchPlaceholder)).toHaveValue("build");
    await expect(inspector.getByText("running", { exact: true })).toBeVisible();
    await expect(inspector.locator("code")).toHaveCount(0);
    expect(reads.map(r => [r.operation, r.node])).toEqual([
      ["recall", "all"], ["session", "hub-e"], ["event", "hub-e"],
      ["recall", "all"], ["session", "hub-e"],
    ]);
    await page.setViewportSize({ width: 730, height: 620 });
    await expect(page.locator('[data-query-layout="single"]')).toBeVisible();
    await inspector.getByRole("button", { name: "Back to results" }).click();
    await expect(rows.first().locator("[data-anchor-trigger]")).toBeFocused();
  });
});
