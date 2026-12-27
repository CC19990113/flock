import type { Page } from "@playwright/test";
import { expect, test } from "../../shared/desktop";
import { getMessages } from "../../../src/i18n";
import type { SessionGraphProgressPayload } from "../../../src/types";
import { syncMessages } from "../../../src/features/sessiongraph/sync/view/messages";

const t = getMessages("en").wizard;
const newEntry = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  process.env.VITE_FLOCK_UI_SYNC_WIZARD === "1";
const setup = { initialized: false, enabled_sources: [], updated_at: 0, syncing: false };
const run: SessionGraphProgressPayload = {
  run_id: "fixture-run", phase: "parsing", total_sessions: 4, processed_sessions: 2,
  entries_indexed: 10, elapsed_ms: 300, recent_items: ["fixture log line"],
  per_source: [{ source: "fixture", status: "parsing", discovered: 4, processed: 2, entries: 10 }],
};

async function countPaints(page: Page) {
  await page.addInitScript(() => {
    const saved = CanvasRenderingContext2D.prototype.clearRect;
    const tracked = new WeakSet<HTMLCanvasElement>();
    let paints = 0;
    CanvasRenderingContext2D.prototype.clearRect = function (...args) {
      if (this.canvas.closest('[role="dialog"]')) tracked.add(this.canvas);
      // Detached canvases count too: an orphaned RAF must fail the test.
      if (tracked.has(this.canvas)) document.documentElement.dataset.syncPaints = String(++paints);
      return saved.apply(this, args);
    };
  });
}

async function expectStopped(page: Page) {
  const dialog = page.getByRole("dialog");
  await expect(dialog.locator("canvas, svg animateMotion")).toHaveCount(0);
  const sample = await page.evaluate(async () => {
    const before = document.documentElement.dataset.syncPaints;
    for (let i = 0; i < 8; i++) await new Promise(resolve => requestAnimationFrame(resolve));
    const loops = document.querySelector('[role="dialog"]')?.getAnimations({ subtree: true })
      .filter(animation => animation.effect?.getTiming().iterations === Infinity).length ?? 0;
    return { before, after: document.documentElement.dataset.syncPaints, loops };
  });
  expect(sample.after).toBe(sample.before);
  expect(sample.loops).toBe(0);
}

test("active sync paints only while visible and stops after completion", async ({ desktop, page }) => {
  await countPaints(page);
  await page.emulateMedia({ reducedMotion: "no-preference" });
  let progress = run;
  let inFlight = 0;
  let peak = 0;
  let settled = 0;
  desktop.http.set("GET /api/v1/sessiongraph/setup", () => ({
    json: { ...setup, syncing: progress.phase !== "done", progress },
  }));
  desktop.http.set("GET /api/v1/sessiongraph/sync-status", async () => {
    peak = Math.max(peak, ++inFlight);
    // Delay beyond the shell's polling interval to expose overlapping requests.
    await new Promise(resolve => setTimeout(resolve, 710));
    inFlight--;
    settled++;
    return { json: { syncing: progress.phase !== "done", progress } };
  });

  await desktop.open();
  await page.bringToFront();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  if (newEntry) {
    const meter = dialog.getByRole("progressbar", { name: t.syncingTitle });
    await expect(meter).toHaveAttribute("aria-valuenow", "50");
    await expect(dialog.locator("canvas, svg animateMotion")).toHaveCount(0);
    await dialog.getByRole("button", { name: t.liveFeedTitle }).click();
    await expect(dialog.getByText("fixture log line")).toBeVisible();
    await dialog.getByRole("button", { name: t.liveFeedTitle }).click();
    await dialog.getByRole("button", { name: new RegExp(syncMessages.en.orbit) }).click();
    await dialog.locator("[data-sync-orbit]").scrollIntoViewIfNeeded();
  } else {
    await dialog.locator(".sg-orbit-stage").scrollIntoViewIfNeeded();
  }
  const paints = async () => Number(await page.locator("html").getAttribute("data-sync-paints"));
  await expect.poll(paints).toBeGreaterThan(1);
  await expect(dialog.locator("svg animateMotion")).toHaveCount(1);
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { configurable: true, value: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expectStopped(page);
  await page.evaluate(() => {
    Reflect.deleteProperty(document, "hidden");
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await expect(dialog.locator("svg animateMotion")).toHaveCount(1);
  await page.emulateMedia({ reducedMotion: "reduce" });
  await expectStopped(page);
  const previous = await paints();
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await expect.poll(paints).toBeGreaterThan(previous);
  await expect.poll(() => settled).toBeGreaterThan(0);
  expect(peak).toBe(1);

  progress = { ...run, phase: "done", phase_progress: 100 };
  desktop.send({ type: "session_graph_progress", payload: progress });
  await expect(dialog.getByText(t.doneTitle)).toBeVisible();
  await expectStopped(page);
  expect(desktop.sockets.size).toBe(1);
});

test.describe("new SyncWizard", () => {
  test.skip(!newEntry, "Requires the grouped shell and VITE_FLOCK_UI_SYNC_WIZARD=1");

  test("keeps the source draft on a failed start, locks writes and shows the terminal error", async ({ desktop, page }) => {
    desktop.http.set("GET /api/v1/sessiongraph/setup", () => ({ json: setup }));
    const source = { source: "demo", display_name: "Demo", available: true, root_path: "/demo",
      total_bytes: 32, session_count: 2, workspaces_sample: [] };
    desktop.http.set("GET /api/v1/sessiongraph/discover", () => ({
      json: { sources: [source, { ...source, source: "other", display_name: "Other" }] },
    }));
    const posts: unknown[] = [];
    let release!: () => void;
    const held = new Promise<void>(resolve => { release = resolve; });
    desktop.http.set("POST /api/v1/sessiongraph/sync", async (_, body) => {
      posts.push(JSON.parse(body!));
      if (posts.length === 1) {
        await held;
        return { status: 500, json: { error: "fixture start error" } };
      }
      return { json: { started: true, run_id: run.run_id } };
    });
    const waiting = { ...run, phase: "discovering", total_sessions: 0, processed_sessions: 0 };
    desktop.http.set("GET /api/v1/sessiongraph/sync-status", () => ({ json: { syncing: true, progress: waiting } }));
    await desktop.open();
    const dialog = page.getByRole("dialog");
    const other = dialog.getByRole("checkbox", { name: "Other" });
    await other.uncheck();
    const start = dialog.getByRole("button", { name: t.startSyncBtn });
    await start.evaluate(button => {
      (button as HTMLButtonElement).click();
      (button as HTMLButtonElement).click();
    });
    await expect(start).toBeDisabled();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeVisible();
    release();
    await expect(dialog.getByRole("alert")).toContainText("fixture start error");
    await expect(other).not.toBeChecked();
    expect(posts).toEqual([{ sources: ["demo"], force: false, save_setup: true }]);
    await start.click();
    const meter = dialog.getByRole("progressbar", { name: t.syncingTitle });
    await expect(meter).toBeVisible();
    await expect(meter).not.toHaveAttribute("aria-valuenow", /.+/);
    desktop.send({ type: "session_graph_progress", payload: { ...run, phase: "error", error: "fixture commit error" } });
    await expect(dialog.getByRole("alert")).toContainText("fixture commit error");
    await expectStopped(page);
    await dialog.getByRole("button", { name: t.retrySyncBtn }).click();
    await expect(start).toBeEnabled();
    expect(posts).toHaveLength(2);
  });
});
