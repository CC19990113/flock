import { test, expect, type Desktop } from "../../shared/desktop";
import { getMessages } from "../../../src/i18n";
import { raw, recall, warning, west, windowPage } from "../../../tests/ui/06/S1/cases";
import type { SessionGraphQueryRequest } from "../../../src/types";
import { federation } from "../../../tests/ui/shared/data";

const globalMemory = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1"
  && (process.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1";

const { app, sessiongraph: sg } = getMessages("en");
const endpoint = "POST /api/v1/sessiongraph/query";

async function openQuery(desktop: Desktop, read: (request: SessionGraphQueryRequest) => unknown) {
  const { page } = desktop;
  if (globalMemory) {
    desktop.http.set("GET /api/v1/federation/status", () => ({ json: {
      ...federation,
      hubs: [windowPage, west].map(({ nodeId, peerPrefix }) => ({
        id: nodeId, display_name: peerPrefix, peer_prefix: peerPrefix, enabled: true, online: true,
      })),
    } }));
  }
  const defaultRead = desktop.http.get(endpoint)!;
  desktop.http.set(endpoint, async (url, body) => {
    const request: SessionGraphQueryRequest = JSON.parse(body ?? "{}");
    if (request.operation === "workspaces") return defaultRead(url, body);
    if (globalMemory && request.operation === "timeline") {
      return { json: { operation: "timeline", sessions: [], truncated: false } };
    }
    return { json: await read(request) };
  });
  await desktop.open({ preferences: { locale: "en" } });
  await page.getByRole("button", { name: app.tabs.sessiongraph.nav, exact: true }).click();
  const main = page.getByRole("main");
  await expect(main.locator("[data-query-layout]")).toHaveCount(globalMemory ? 0 : 1);
  await expect(main.locator(".gm-workbench")).toHaveCount(globalMemory ? 1 : 0);
  if (globalMemory) {
    await expect(main.locator(".gm-feed-pane")).toHaveCSS("overflow-y", "auto");
    const modes = main.getByRole("group", { name: sg.modeLabel, exact: true });
    await expect(modes.getByRole("button")).toHaveCount(3);
    await expect(modes.locator('[aria-pressed="true"]')).toHaveCount(1);
  }
  await main.getByRole("combobox", { name: sg.nodeLabel, exact: true }).click();
  await page.getByRole("option", { name: sg.nodeAll }).click();
  await main.getByPlaceholder(sg.searchPlaceholder).fill("build");
  await main.getByRole("button", { name: sg.searchBtn, exact: true }).click();
  return main.locator(globalMemory ? ".gm-recall-card" : "[data-query-row]");
}

// These contracts exercise the shared query page in the sessiongraph rollback build.
if (!globalMemory) test.describe("SessionGraph query workspace", () => {

  test("keyboard signals, node-bound preview, collapse during read and return focus", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 900, height: 620 });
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
    await expect(rows).toHaveCount(2);
    await expect(page.getByText(sg.degradedBadge)).toBeVisible();
    await expect(page.getByText(/South.*timeout/)).toBeVisible();
    const signals = rows.first().locator("summary");
    await signals.focus();
    await signals.press("Enter");
    await expect(rows.first().getByText(/Vector similarity.*Unavailable/)).toBeVisible();
    const trigger = rows.nth(1).locator("[data-anchor-trigger]");
    await trigger.click();
    const dialog = page.getByRole("dialog");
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
    await page.getByRole("button", { name: app.tabs.rooms.nav }).first().click();
    await expect(inspector).toHaveCount(0);
    await page.getByRole("button", { name: app.tabs.sessiongraph.nav, exact: true }).click();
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

if (globalMemory) test.describe("Global Memory", () => {
  test("keeps cross-node results and ignores a late inspector after Escape", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 900, height: 620 });
    const reads: string[] = [];
    let release!: () => void;
    const delayed = new Promise<void>(resolve => { release = resolve; });
    const rows = await openQuery(desktop, async request => {
      if (request.operation === "recall") {
        expect(request).toMatchObject({ node: "all", query: "build" });
        return { ...recall, truncated: false, degraded: true, remoteErrors: [warning] };
      }
      if (request.operation !== "session") throw new Error("Unexpected query operation");
      reads.push(request.node!);
      if (request.node === west.nodeId) {
        await delayed;
        return { ...windowPage, nodeId: west.nodeId, peerPrefix: west.peerPrefix,
          entries: [{ ...windowPage.entries[0], text: "late west result" }] };
      }
      return windowPage;
    });
    try {
      await expect(rows).toHaveCount(2);
      await expect(page.getByText(sg.degradedBadge, { exact: true })).toBeVisible();
      await expect(page.locator(".gm-remote-warn")).toContainText("South: timeout");
      await expect(rows.first().locator(".gm-sig-chip.bm25")).toContainText("#2");
      await expect(rows.first().locator(".gm-sig-chip.vec")).toHaveCount(0);
      await rows.nth(1).press("Enter");
      const inspector = page.locator(".gm-inspector-pane");
      await expect(inspector.getByText(sg.loadingWindow)).toBeVisible();
      await expect.poll(() => reads).toEqual(["hub-w"]);
      await page.keyboard.press("Escape");
      await expect(inspector).toBeHidden();
      await expect(rows.nth(1)).toBeVisible();
      await rows.first().press("Enter");
      await expect(inspector.getByText("running", { exact: true })).toBeVisible();
      const late = page.waitForResponse(response => response.url().endsWith("/sessiongraph/query")
        && response.request().postDataJSON()?.node === west.nodeId);
      release();
      await (await late).finished();
      await expect(inspector.getByText("running", { exact: true })).toBeVisible();
      await expect(inspector.getByText("late west result")).toHaveCount(0);
      expect(reads).toEqual(["hub-w", "hub-e"]);
    } finally {
      release();
    }
  });

  test("opens the selected node's raw event and replays a search without retaining raw data", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 1500, height: 800 });
    const reads: SessionGraphQueryRequest[] = [];
    const rows = await openQuery(desktop, request => {
      reads.push(request);
      if (request.operation === "recall") return { ...recall, truncated: false };
      if (request.operation === "session") return windowPage;
      if (request.operation === "event") return raw;
      throw new Error("Unexpected query operation");
    });
    await expect(rows).toHaveCount(2);
    const inspector = page.locator(".gm-inspector-pane");
    await inspector.getByRole("button", { name: sg.expandToolBtn }).click();
    await expect(inspector.locator(".gm-raw-pre")).toContainText("command");
    expect(reads.map(r => [r.operation, r.node])).toEqual([
      ["recall", "all"], ["session", "hub-e"], ["event", "hub-e"],
    ]);
    await page.getByRole("button", { name: app.tabs.rooms.nav }).first().click();
    await expect(inspector).toHaveCount(0);
    await page.getByRole("button", { name: app.tabs.sessiongraph.nav, exact: true }).click();
    await page.locator(".gm-quick-pill.subtle").filter({ hasText: /^build$/ }).click();
    await expect(page.getByPlaceholder(sg.searchPlaceholder)).toHaveValue("build");
    await expect(inspector.getByText("running", { exact: true })).toBeVisible();
    await expect(inspector.locator(".gm-raw-pre")).toHaveCount(0);
    expect(reads.slice(3).map(r => [r.operation, r.node])).toEqual([
      ["recall", "local"], ["session", "hub-e"],
    ]);
    await page.setViewportSize({ width: 730, height: 620 });
    await expect(rows.first()).toBeHidden();
    await inspector.getByRole("button", { name: sg.inspectorBackBtn }).click();
    await expect(rows.first()).toBeVisible();
    await expect(inspector).toBeHidden();
  });
});
