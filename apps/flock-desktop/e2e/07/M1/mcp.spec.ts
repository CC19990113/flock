import type { Locator, Page } from "@playwright/test";
import type { AdoptMcpRequest } from "../../../src/types";
import { initial, overview, result, server } from "../../../tests/ui/07/M1/cases";
import { expect, test, type Desktop } from "../../shared/desktop";
import { settle, visit } from "../../shared/navigation";

const overviewPath = "GET /api/v1/mcp/overview";
const adoptPath = "POST /api/v1/mcp/adopt";
const flag = process.env.VITE_FLOCK_UI_OPERATIONS;

async function open(desktop: Desktop, page: Page, key: "discovered:atlas" | "managed:scope-test") {
  desktop.http.set(overviewPath, () => ({ json: overview }));
  await desktop.open();
  await visit(page, "mcp");
  await expect(page.getByRole("button", { name: "Add MCP", exact: true })).toBeEnabled();
  const catalog = page.locator('[data-catalog="mcp"]');
  if (flag !== undefined) await expect(catalog).toHaveCount(flag === "1" ? 1 : 0);
  if (await catalog.count()) await catalog.locator(`[data-asset-key="mcp:${key}"]`).click();
}

async function twice(button: Locator) {
  await button.evaluate(element => {
    (element as HTMLButtonElement).click();
    (element as HTMLButtonElement).click();
  });
}

test("both MCP entries discard cancelled, edited and late adoption previews", async ({ desktop, page }) => {
  const calls: AdoptMcpRequest[] = [];
  let release!: () => void;
  const delayed = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set(adoptPath, async (_, text) => {
    const req = JSON.parse(text!) as AdoptMcpRequest;
    calls.push(req);
    const first = calls.length === 1;
    if (first) await delayed;
    return { json: result(req.dry_run, first ? "obsolete" : "current draft") };
  });
  await open(desktop, page, "discovered:atlas");
  await page.getByRole("button", { name: "Adopt & Take Over", exact: true }).click();
  const draft = page.getByRole("dialog", { name: /Adopt & Take Over MCP/ });
  const preview = draft.getByRole("button", { name: "Preview Dry-Run Diff" });
  const confirm = page.getByRole("button", { name: "Confirm Adopt & Take Over" });
  await preview.click();
  await expect.poll(() => calls.length).toBe(1);
  await expect(page.getByRole("dialog", { name: "Review changes" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(preview).toBeFocused();
  await draft.locator('input[type="radio"][value="custom:remote"]').check();
  await expect(draft.locator('input[type="checkbox"][value="custom:remote"]')).toBeDisabled();
  await preview.click();
  await expect(confirm).toBeEnabled();
  release();
  await settle(page);
  const review = page.getByRole("dialog", { name: "Review changes" });
  await expect(review).toContainText("current draft");
  await expect(review).not.toContainText("obsolete");
  await review.getByRole("button", { name: "Cancel", exact: true }).click();
  await draft.locator('input[type="checkbox"][value="antigravity"]').uncheck();
  await draft.getByRole("button", { name: "Claude", exact: true }).click();
  await expect(confirm).toHaveCount(0);
  expect(calls.every(req => req.dry_run)).toBe(true);
  await preview.click();
  await expect(confirm).toBeEnabled();
  await twice(confirm);
  await expect(page.getByRole("dialog", { name: "Change results" })).toContainText("updated");
  const edited = { ...initial, source_harness: "custom:remote", enabled_peers: ["antigravity"],
    take_over_harnesses: ["claude"] };
  expect(calls).toEqual([
    { ...initial, dry_run: true },
    { ...initial, source_harness: "custom:remote", dry_run: true },
    { ...edited, dry_run: true }, { ...edited, dry_run: false },
  ]);
});

test("a reentrant draft edit invalidates the displayed review before another click", async ({ desktop, page }) => {
  desktop.http.set(adoptPath, (_, body) => ({ json: result(JSON.parse(body!).dry_run) }));
  await open(desktop, page, "discovered:atlas");
  await page.getByRole("button", { name: "Adopt & Take Over", exact: true }).click();
  const preview = page.getByRole("button", { name: "Preview Dry-Run Diff" });
  const confirm = page.getByRole("button", { name: "Confirm Adopt & Take Over" });
  for (const selector of ['input[type="radio"][value="custom:remote"]', 'input[type="checkbox"][value="claude"]']) {
    await preview.click();
    await expect(confirm).toBeEnabled();
    // Simulate an edit delivered to the underlying draft while the review owns focus.
    await page.locator(selector).evaluate(input => (input as HTMLInputElement).click());
    await expect(confirm).toHaveCount(0);
    await expect(preview).toBeEnabled();
  }
  expect(desktop.requests.filter(key => key === adoptPath)).toHaveLength(2);
});

test("both entries reject implicit all-target takeover after deselecting every writable target", async ({ desktop, page }) => {
  await open(desktop, page, "discovered:atlas");
  await page.getByRole("button", { name: "Adopt & Take Over", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await dialog.locator('input[type="checkbox"][value="antigravity"]').uncheck();
  await dialog.locator('input[type="checkbox"][value="claude"]').uncheck();
  await expect(dialog.getByRole("button", { name: "Preview Dry-Run Diff" })).toBeDisabled();
  await expect(dialog).toContainText("Empty selections");
  await page.keyboard.press("Escape");
  expect(desktop.requests).not.toContain(adoptPath);
});

test("the form and JSON editor preserve a failed draft, lock the edited ID and never resubmit", async ({ desktop, page }) => {
  const calls: unknown[] = [];
  desktop.http.set("POST /api/v1/mcp/servers", (_, text) => {
    calls.push(JSON.parse(text!));
    return { status: 500, json: { error: "save refused" } };
  });
  await open(desktop, page, "managed:scope-test");
  await page.getByRole("button", { name: "Edit", exact: true }).click();
  const editor = page.getByRole("dialog", { name: /Edit MCP Server/ });
  await editor.getByRole("tab", { name: "Raw JSON" }).click();
  const raw = editor.getByRole("textbox", { name: "Server Config JSON" });
  await raw.fill("{");
  await editor.getByRole("button", { name: "Save Server" }).click();
  await expect(editor.getByRole("alert")).toContainText("Invalid JSON");
  const transport = { type: "sse", url: "https://mock.test/new", headers: { MODE: "demo" } };
  await raw.fill(JSON.stringify({ id: "another", transport }));
  await editor.getByRole("tab", { name: "Form", exact: true }).click();
  await expect(editor.getByLabel("Server ID")).toHaveValue(server.server.id);
  await expect(editor.getByLabel("Endpoint URL")).toHaveValue(transport.url);
  await editor.getByRole("button", { name: "Save Server" }).click();
  const confirm = page.getByRole("button", { name: "Confirm changes" });
  await expect(confirm).toBeEnabled();
  expect(calls).toHaveLength(0);
  await twice(confirm);
  const outcome = page.getByRole("dialog", { name: "Change results" });
  await expect(outcome).toContainText("save refused");
  await page.keyboard.press("Escape");
  await expect(editor.getByLabel("Endpoint URL")).toHaveValue(transport.url);
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ id: server.server.id, transport });
});

test("delete identifies the affected server and restoration, then cancels with no write", async ({ desktop, page }) => {
  await open(desktop, page, "managed:scope-test");
  const trigger = page.getByRole("button", { name: "Delete", exact: true });
  await trigger.click();
  const review = page.getByRole("dialog", { name: "Review changes" });
  await expect(review).toContainText(server.server.id);
  await expect(review).toContainText("restored automatically");
  await page.keyboard.press("Escape");
  await expect(trigger).toBeFocused();
  expect(desktop.requests.filter(key => key.startsWith("DELETE "))).toHaveLength(0);
});

test.describe("M1 operations catalog", () => {
  test.skip(flag !== "1", "Requires the 02c operations build and matching test flag");

  test("keeps the last catalog on a malformed response, then retries to a real empty result", async ({ desktop, page }) => {
    desktop.http.set("GET /api/v1/harnesses", () => ({ json: [] }));
    await open(desktop, page, "managed:scope-test");
    const catalog = page.locator('[data-catalog="mcp"]');
    desktop.http.set(overviewPath, () => ({ json: { managed: [] } }));
    await page.getByRole("button", { name: "Refresh / Scan" }).click();
    const error = page.getByRole("main").getByRole("alert");
    await expect(error).toContainText("last successful result");
    await expect(catalog.getByRole("button", { name: "Edit", exact: true })).toBeDisabled();
    desktop.http.set(overviewPath, () => ({ json: { managed: [], discovered: [] } }));
    await error.getByRole("button", { name: "Retry" }).click();
    await expect(catalog).toContainText("Click Add MCP");
    await expect(catalog.locator("[data-asset-key]")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Add MCP", exact: true })).toBeEnabled();
  });

  test("inspector ignores a late tools query and displays only the selected schema", async ({ desktop, page }) => {
    let release!: () => void;
    const delayed = new Promise<void>(resolve => { release = resolve; });
    const server = "scope-test";
    desktop.http.set("POST /api/v1/mcp/tools/list", async (_, text) => {
      const { query } = JSON.parse(text!);
      if (!query) await delayed;
      return { json: { servers: [], tools: [{ server, tool: query || "obsolete" }] } };
    });
    desktop.http.set("POST /api/v1/mcp/tools/schema", (_, text) => {
      const { tool } = JSON.parse(text!);
      return { json: { server, tool, inputSchema: { title: tool } } };
    });
    await open(desktop, page, "managed:scope-test");
    await page.getByRole("button", { name: "2 tools", exact: true }).click();
    const inspector = page.getByRole("dialog", { name: /Inspector/ });
    await expect.poll(() => desktop.requests.includes("POST /api/v1/mcp/tools/list")).toBe(true);
    await inspector.getByRole("searchbox").fill("chosen");
    await expect(inspector.locator("code")).toContainText("chosen");
    release();
    await settle(page);
    await expect(inspector).not.toContainText("obsolete");
    await expect(inspector.locator("code")).toContainText("chosen");
  });
});
