import type { SessionGraphProgressPayload } from "../../src/types";
import { expect, test, type Desktop } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";

const shell = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1";
const pageWorkspace = shell &&
  (process.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1";
const wizardWorkspace = shell && process.env.VITE_FLOCK_UI_SYNC_WIZARD === "1";

const parsing: SessionGraphProgressPayload = {
  run_id: "qa-progress", phase: "parsing", total_sessions: 4, processed_sessions: 2,
  elapsed_ms: 300, entries_indexed: 10, per_source: [], recent_items: [],
};

async function openSync(desktop: Desktop, progress: SessionGraphProgressPayload) {
  const { page } = desktop;
  desktop.http.set("GET /api/v1/sessiongraph/setup", () => ({ json: {
    initialized: true, enabled_sources: [], updated_at: 1, syncing: true, progress,
  } }));
  // The memory dashboard reads the timeline before a query is submitted.
  const endpoint = "POST /api/v1/sessiongraph/query";
  const read = desktop.http.get(endpoint)!;
  desktop.http.set(endpoint, (url, body) => {
    if (JSON.parse(body ?? "{}").operation === "timeline") {
      return { json: { operation: "timeline", sessions: [], truncated: false } };
    }
    return read(url, body);
  });
  await desktop.open();
  await visit(page, "sessiongraph");
  const main = page.locator("main");
  await expect(main.locator("[data-query-layout]")).toHaveCount(pageWorkspace ? 0 : 1);
  await expect(main.locator(".gm-workbench")).toHaveCount(pageWorkspace ? 1 : 0);
  await expect(main.locator(".gm-mode-seg")).toHaveCount(pageWorkspace ? 1 : 0);
  await expect(main.locator(".sg-mode-toggle")).toHaveCount(0);
  const pill = page.locator("header .sync-pill");
  const index = main.locator('[role="progressbar"]');
  await expect(pill).toBeVisible();
  await expect(index).toBeVisible();
  const dialog = page.getByRole("dialog");
  const wizard = dialog.locator(wizardWorkspace
    ? '[data-sync-wizard="syncing"] [role="progressbar"]'
    : '.sg-orbit-stage svg[role="img"]');
  async function openWizard() {
    await expect(dialog).toHaveCount(0);
    await pill.click();
    await expect(dialog).toHaveCount(1);
    await expect(wizard).toBeVisible();
    await expect(dialog.locator(wizardWorkspace ? ".sg-orbit-stage" : "[data-sync-wizard]")).toHaveCount(0);
    test.info().annotations.push({ type: "sessiongraph", description:
      `${pageWorkspace ? "SessionGraphPage" : "SessionGraphView"} + ${wizardWorkspace ? "SyncWizard" : "SessionGraphWizard"}` });
  }
  return { pill, index, wizard, openWizard };
}

test("08 sessiongraph shares measured progress and ignores an older poll after a WS update", async ({ desktop, page }) => {
  let latest = parsing;
  let pending = 0;
  let peak = 0;
  let polls = 0;
  let release!: () => void;
  const hold = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set("GET /api/v1/sessiongraph/sync-status", async () => {
    const progress = latest;
    peak = Math.max(peak, ++pending);
    if (++polls === 1) await hold;
    pending--;
    return { json: { syncing: true, progress } };
  });
  try {
    const { pill, index, wizard, openWizard } = await openSync(desktop, parsing);
    const check = async (value: string) => {
      await expect(pill).toContainText(value + "%");
      await expect(index).toHaveAttribute("aria-valuenow", value);
      if (wizardWorkspace) {
        await expect(wizard).toHaveAttribute("aria-valuenow", value);
      } else {
        await expect(wizard).toContainText(value + "%");
      }
    };
    await openWizard();
    await check("50");
    await expect.poll(() => polls).toBe(1);
    latest = { ...parsing, phase: "writing", processed_sessions: 4, phase_progress: 50 };
    desktop.send({ type: "session_graph_progress", payload: latest });
    await check("96");
    const late = page.waitForResponse(response => response.url().endsWith("/sessiongraph/sync-status"));
    release();
    await (await late).finished();
    await settle(page);
    await check("96");
    expect(peak).toBe(1);
    expect(desktop.socketOpens).toBe(1);
    expect(desktop.peakSockets).toBe(1);
    desktop.send({ type: "session_graph_progress", payload: { ...latest, phase: "done" } });
    await expect(index).toHaveCount(0);
    await expect(pill).toHaveCount(0);
    test.info().annotations.push({ type: "progress", description:
      "50% → 96% → 96% after stale poll, peak polls=" + peak + ", WS opens=" + desktop.socketOpens });
  } finally {
    release();
  }
});

test("08 sessiongraph keeps an unknown total indeterminate on the page, wizard and title bar", async ({ desktop, page }, info) => {
  const progress = { ...parsing, phase: "discovering", total_sessions: 0, processed_sessions: 0, entries_indexed: 0 };
  desktop.http.set("GET /api/v1/sessiongraph/sync-status", () => ({ json: { syncing: true, progress } }));
  const { pill, index, wizard, openWizard } = await openSync(desktop, progress);
  await expect(index).toHaveAttribute("data-state", "indeterminate");
  expect(await index.getAttribute("aria-valuenow")).toBeNull();
  const title = await pill.innerText();
  await page.screenshot({ path: info.outputPath("discovery.png") });
  await openWizard();
  if (wizardWorkspace) {
    await expect(wizard).toHaveAttribute("data-state", "indeterminate");
    expect(await wizard.getAttribute("aria-valuenow")).toBeNull();
  } else {
    await expect(wizard).toContainText("—");
  }
  await info.attach("discovery", { contentType: "application/json", body: JSON.stringify({
    progress, title, index: await index.getAttribute("data-state"),
    wizard: wizardWorkspace ? await wizard.getAttribute("data-state") : await wizard.textContent(),
  }) });
  expect(title, "Unknown total must not imply a measured percentage").not.toMatch(/\d+\s*%/);
});
