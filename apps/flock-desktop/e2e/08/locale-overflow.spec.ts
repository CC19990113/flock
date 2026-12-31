import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";

// Bundle just the component harness in memory. Never replace the desktop dist,
// start a hub, request external resources or save images on assertion failures.
test.use({ screenshot: "off", trace: "off" });
let script: string;
let styles: string;
test.beforeAll(async () => {
  const { build } = await import("vite");
  const result = await build({
    root: fileURLToPath(new URL("../../", import.meta.url)),
    // Use the desktop alias and Tailwind plugins so the layout matches the app.
    envFile: false, publicDir: false, logLevel: "error",
    build: {
      outDir: "qa/ui/output/post-08-build", write: false, minify: false, target: "esnext",
      rollupOptions: {
        input: fileURLToPath(new URL("./locale-fixture.tsx", import.meta.url)),
        output: { inlineDynamicImports: true },
      },
    },
  });
  if (!("output" in result)) throw new Error("Expected a single browser bundle");
  script = result.output.map(file => file.type === "chunk" ? file.code : "").join("");
  styles = result.output.map(file => file.type === "asset" && file.fileName.endsWith(".css") ? file.source : "").join("");
  expect(styles).toContain(".wrap-anywhere");
});

test("memory recovery wraps Hub errors and rebuilds a legacy index locally", async ({ page }) => {
  await page.setViewportSize({ width: 1120, height: 720 });
  const error = "SESSIONGRAPH_CORRUPT: C:\\Users\\" + "a".repeat(200) + "\\sessiongraph.db";
  const requests: unknown[] = [];
  let legacy = false;
  await page.route("**/*", route => {
    const req = route.request();
    if (req.resourceType() === "document") {
      return route.fulfill({ contentType: "text/html", body: '<!doctype html><div id="root"></div>' });
    }
    const path = new URL(req.url()).pathname;
    if (path === "/api/v1/sessiongraph/status") {
      if (!legacy) return route.fulfill({ status: 500, json: { code: "SESSIONGRAPH_CORRUPT", error, retryable: false } });
      return route.fulfill({ json: { operation: "status", indexed: !!requests.length,
        schemaVersion: requests.length ? 7 : 3, needsRebuild: !requests.length, bySource: [] } });
    }
    if (path === "/api/v1/sessiongraph/query") {
      const body = req.postDataJSON();
      if (body.operation === "index") requests.push(body);
      return route.fulfill({ json: { operation: body.operation, failed: [], discovered: 0,
        added: 0, updated: 0, skipped: 0, elapsedMs: 1, sessions: [], workspaces: [], cards: [], total: 0 } });
    }
    return route.abort();
  });
  await page.goto("http://localhost/#recovery");
  await page.addStyleTag({ content: styles });
  await page.addScriptTag({ type: "module", content: script });
  for (const pane of [".gm-feed-pane", ".gm-dashboard"]) {
    const alert = page.locator(pane).getByRole("alert");
    await expect(alert).toContainText(error);
    await expect(alert).not.toContainText("retryable");
    expect(await alert.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  }
  legacy = true;
  const feed = page.locator(".gm-feed-pane");
  await feed.getByRole("button", { name: "Retry" }).click();
  await expect(feed).toContainText("older version of Flock");
  expect(requests).toEqual([]);
  await feed.getByRole("button", { name: "Re-index", exact: true }).click();
  await expect(page.locator(".gm-engine-pill")).toHaveText("v7");
  await expect(feed).not.toContainText("older version of Flock");
  expect(requests).toEqual([{ operation: "index", node: "local" }]);
});

for (const locale of ["en", "zh-CN"]) for (const width of [760, 1280]) {
  test(locale + " long paths and source names at " + width, async ({ page }) => {
    await page.setViewportSize({ width, height: 820 });
    await page.addInitScript(lang => {
      localStorage.setItem("flock.desktop.preferences.v1", JSON.stringify({ locale: lang, motion: "reduce" }));
    }, locale);
    await page.route("**/*", route => {
      const request = route.request();
      if (request.resourceType() !== "document") return route.abort();
      return route.fulfill({ contentType: "text/html", body: '<!doctype html><meta charset="utf-8"><div id="root"></div>' });
    });
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    async function open(surface: string, ready: string) {
      await page.goto("http://localhost/" + surface + "#" + surface);
      await page.addStyleTag({ content: styles });
      await page.addScriptTag({ type: "module", content: script });
      await expect(page.locator(ready).first(), errors.join(", ")).toBeVisible();
      await expect(page.locator("html")).toHaveAttribute("lang", locale);
    }
    async function check(selectors: string) {
      const overflow = await page.locator("html,body,#root," + selectors).evaluateAll(nodes =>
        nodes.filter(node => node.clientWidth && node.scrollWidth > node.clientWidth)
          .map(node => [node.className || node.tagName, node.scrollWidth, node.clientWidth].join(" ")));
      expect.soft([...new Set(overflow)], selectors).toEqual([]);
    }
    await open("memory", ".gm-recent-card");
    await check(".page-scroll,.gm-shell,.gm-command-deck,.gm-workbench,.gm-feed-pane,.gm-source-chip,.gm-remote-warn,.gm-card,.gm-card-head,.gm-dashboard,.gm-dist-row");
    // Ellipsis must stay on the long label, leaving short names and controls intact.
    const short = page.locator(".gm-source-chip").filter({ hasText: /Claude/i });
    await expect(short).toBeVisible();
    await expect(page.locator(".gm-recent-card").last()).toContainText("sample-note");
    await check(".gm-source-chip:last-child [title],.gm-recent-card:last-child .pill,.gm-recent-card:last-child .gm-card-title");
    await short.focus();
    await expect(short).toBeFocused();
    await expect(short).not.toHaveCSS("overflow-x", "hidden");
    const dropdown = page.getByRole("combobox").first();
    await dropdown.focus();
    await page.keyboard.press("Tab");
    await page.keyboard.press("Shift+Tab");
    await expect(dropdown).toBeFocused();
    await expect(dropdown).not.toHaveCSS("box-shadow", "none");
    await page.keyboard.press("Enter");
    await expect(page.getByRole("listbox")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dropdown).toBeFocused();
    await page.locator(".gm-recent-card").first().click();
    await expect(page.locator(".gm-msg").first()).toBeVisible();
    await check(".gm-shell,.gm-inspector-pane,.gm-inspector-head,.gm-inspector-title-row,.gm-inspector-scroll,.gm-msg,.gm-transcript");
    await page.locator(".gm-send-header-btn").click();
    await expect(page.locator(".gm-send-peer-chip")).toBeVisible();
    await check(".modal-panel,.modal-body,.gm-send-body,.gm-send-source-card,.gm-send-peer-list,.gm-send-preview");
    await page.keyboard.press("Escape");
    await page.locator(".gm-insp-tab").nth(1).click();
    const error = page.locator(".gm-inspector-error");
    await expect(error).toContainText(locale === "en" ? "Invalid session files response" : "会话文件响应无效");
    await expect(error.locator("button").first()).toHaveText(locale === "en" ? "Retry" : "重试");
    await page.locator(".gm-deck-actions [aria-pressed]").filter({ hasText: /Vault|记忆库/ }).click();
    await expect(page.locator(".gm-vault .gm-card").first()).toBeVisible();
    await check(".gm-vault-pane,.gm-vault,.gm-vault .gm-card,.gm-vault .gm-kpi-card,.gm-vault .gm-card-list");

    await open("goals", ".goal-task-card");
    await check(".goals-view,.goals-split,.goals-detail,.goals-scroll,.goals-view .card,.goal-task-card");
    await page.locator(".goals-detail button").filter({ hasText: /Pause|暂停/ }).first().click();
    await expect.soft(page.locator("[data-sonner-toast]").first()).toContainText(locale === "en" ? "Goal request failed" : "目标请求失败");

    const action = async (expected: string) => expect(page.locator("body")).toHaveAttribute("data-action", expected);
    await page.locator(".goals-view input.input").first().fill("sample-note");
    await page.locator(".goals-view input.input").first().press("Control+Enter");
    await action("answer");
    await page.getByRole("button", { name: /Retry|重试/i }).first().click();
    await action("retry");
    const prompt = page.locator('.goals-detail [role="group"][aria-busy]');
    await page.locator(".goals-detail .btn-danger").click();
    await expect(prompt.getByRole("button").last()).toBeFocused();
    await prompt.locator(".btn-danger").click();
    await action("cancel");
    await open("approval", ".goal-task-card");
    await page.locator(".goals-detail .btn-primary").click();
    await expect(prompt.getByRole("button").last()).toBeFocused();
    await prompt.locator(".btn-primary").click();
    await action("approve");
    await open("paused", ".goal-task-card");
    await page.locator(".goals-detail .btn-primary").first().click();
    await action("resume");
    for (const style of ["classic", "modern"]) {
      await open(style + "-select", style === "classic" ? ".sg-source-card" : 'input[type="checkbox"]');
      await check(".modal-panel,.modal-body,.modal-footer,.sg-source-grid,.sg-source-card,.sg-source-card-head,[data-sync-wizard],label");
      if (style === "classic") {
        const label = page.locator('.sg-source-name[title="Codex"]');
        await expect(label).toBeVisible();
        await check('.sg-source-name[title="Codex"]');
      }
      await open(style, '[role="progressbar"]');
      if (style === "modern") {
        await page.locator('[data-sync-phase] button[aria-expanded="false"]').first().click();
        await expect(page.locator("[data-sync-orbit] title")).toHaveCount(15);
      } else {
        await expect(page.locator(".sg-per-source-row")).toHaveCount(15);
      }
      await check(".modal-panel,.modal-body,.modal-footer,.sg-per-source-row,.sg-per-source-top,[data-sync-phase],[data-sync-orbit],ol,li");
    }
    expect(errors).toEqual([]);
  });
}
