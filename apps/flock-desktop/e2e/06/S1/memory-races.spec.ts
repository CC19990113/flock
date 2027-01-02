import type { Page } from "@playwright/test";
import { expect, test, type Desktop } from "../../shared/desktop";
import { settle } from "../../shared/navigation";
import { button, choose, gate, graphPath, initialSetup, modeButton, openMemory, pane, progress,
  queryPath, rows, setupWizard, sg, submit, wizard, type MemoryScenario } from "../../shared/pr7Scenario";
import type { SessionGraphQueryRequest } from "../../../src/types";

function delay(scenario: MemoryScenario, match: (q: SessionGraphQueryRequest) => boolean) {
  const hold = gate();
  const { page } = scenario.desktop;
  scenario.beforeRead = async q => { if (match(q)) await hold.wait; };
  return {
    started: () => expect.poll(() => scenario.queries.some(match)).toBe(true),
    release: hold.release,
    async flush() {
      const late = page.waitForResponse(r => r.url().endsWith(queryPath) && match(r.request().postDataJSON()));
      hold.release();
      await (await late).finished();
      await settle(page);
    },
  };
}

for (const change of ["query", "mode", "source", "workspace"] as const) {
  test("new " + change + " survives a stale recall response", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop);
    const old = delay(scenario, q => q.operation === "recall" && q.query === "build" && !q.source && !q.workspace);
    try {
      await submit(page);
      await old.started();
      if (change === "query") {
        await button(page, "Clear query").click();
        await submit(page, "ship");
      } else if (change === "mode") await modeButton(page, "search");
      else if (change === "source") await choose(page, sg.sourceLabel, sg.sources.kimi);
      else await choose(page, sg.workspaceLabel, "other (2)");
      const mode = change === "mode" ? "search" : "recall";
      const cards = rows(page, mode);
      const check = async () => {
        await expect(cards).toHaveCount(1);
        if (change === "mode") {
          await expect(cards.locator("mark")).toHaveText("build");
          await expect(rows(page)).toHaveCount(0);
        } else if (change === "query") await expect(cards).toContainText("Local ship digest");
        else if (change === "source") await expect(cards).toContainText(sg.sources.kimi);
        else await expect(cards.getByTitle("/other", { exact: true })).toHaveAttribute("title", "/other");
        await expect(pane(page).getByRole("tabpanel")).toContainText("Local anchor");
      };
      await check();
      await old.flush();
      await check();
      expect(scenario.requests("session")).toHaveLength(1);
    } finally { old.release(); }
  });
}

test("timeline cannot paint an earlier source over the new source", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  const old = delay(scenario, q => q.operation === "timeline" && q.source === "kimi");
  try {
    await choose(page, sg.sourceLabel, sg.sources.kimi);
    await old.started();
    await choose(page, sg.sourceLabel, sg.sources.qoder);
    const card = rows(page, "timeline");
    await expect(card).toContainText(sg.sources.qoder);
    await old.flush();
    await expect(card).toContainText(sg.sources.qoder);
    await expect(card).not.toContainText(sg.sources.kimi);
  } finally { old.release(); }
});

async function loadTab(page: Page, operation: "event" | "touched" | "trace") {
  const inspector = pane(page);
  if (operation === "event") await button(inspector, sg.expandToolBtn).click();
  else await inspector.getByRole("tab", {
    name: operation === "touched" ? sg.inspectorTabFiles : sg.inspectorTabLineage,
  }).click();
  return operation === "event" ? inspector.locator(".gm-raw-pre") : inspector.getByRole("tabpanel");
}

for (const operation of ["event", "touched", "trace"] as const) {
  test(operation + " drops the old hub response even with the same session and anchor", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop);
    const old = delay(scenario, q => q.operation === operation && q.node === "hub-e");
    try {
      await choose(page, sg.nodeLabel, "East lab (east)");
      await submit(page);
      await expect(pane(page)).toContainText("East lab anchor");
      await loadTab(page, operation);
      await old.started();
      await choose(page, sg.nodeLabel, "West lab (west)");
      await expect(pane(page)).toContainText("West lab anchor");
      const active = await loadTab(page, operation);
      await expect(active).toContainText("West lab");
      await old.flush();
      await expect(active).toContainText("West lab");
      await expect(active).not.toContainText("East lab");
      expect(scenario.requests(operation).map(q => q.node)).toEqual(["hub-e", "hub-w"]);
    } finally { old.release(); }
  });
}

const sync = graphPath + "/sync";
const poll = sync + "-status";
const terminal = progress("run-1", "done");
const active = { ...progress("run-2"), current_workspace: "/active-workspace" };

async function startWizard(desktop: Desktop, previous = false) {
  const { page } = desktop;
  // Observe delivery in the page, independently of whether the shell renders or buffers a frame.
  await page.addInitScript(() => {
    window.WebSocket = class extends WebSocket {
      constructor(...args: ConstructorParameters<typeof WebSocket>) {
        super(...args);
        this.addEventListener("message", event => {
          const message = JSON.parse(event.data);
          if (message.type === "session_graph_progress") {
            document.documentElement.dataset.lastSync = message.payload.run_id + "/" + message.payload.phase;
          }
        });
      }
    };
  });
  const gateSetup = gate();
  setupWizard(desktop);
  desktop.http.set("GET " + graphPath + "/setup", async () => {
    await gateSetup.wait;
    return { json: previous ? { ...initialSetup, progress: terminal } : initialSetup };
  });
  try { await desktop.open(); } finally { gateSetup.release(); }
  const dialog = page.getByRole("dialog");
  if (previous) {
    await expect(dialog.getByText(wizard.doneTitle, { exact: true })).toBeVisible();
    await button(dialog, wizard.resyncBtn).click();
  }
  await button(dialog, wizard.startSyncBtn).click();
  return dialog;
}

for (const channel of ["WS", "poll"] as const) {
  /** Wave-3 fail-first: shell progress must reject the previous run on both transports. */
  test("run-2 ignores a late run-1 " + channel + " completion", async ({ desktop, page }) => {
    const hold = gate();
    let polls = 0;
    desktop.http.set("POST " + sync, () => ({ json: { started: true, run_id: active.run_id } }));
    desktop.http.set("GET " + poll, async () => {
      polls++;
      await hold.wait;
      return { json: channel === "poll" ? { syncing: false, progress: terminal } : { syncing: true, progress: active } };
    });
    try {
      const dialog = await startWizard(desktop, true);
      await expect.poll(() => desktop.requests.filter(r => r === "POST " + sync)).toHaveLength(1);
      await expect(dialog.getByRole("img", { name: wizard.syncingTitle })).toBeVisible();
      desktop.send({ type: "session_graph_progress", payload: active });
      const current = dialog.getByText(/active-workspace/);
      await expect(current).toBeVisible();
      await expect.poll(() => polls).toBe(1);
      if (channel === "WS") {
        desktop.send({ type: "session_graph_progress", payload: terminal });
        await expect(page.locator("html")).toHaveAttribute("data-last-sync", "run-1/done");
      } else {
        const late = page.waitForResponse(r => r.url().endsWith(poll));
        hold.release();
        await (await late).finished();
      }
      await settle(page);
      await expect(dialog.getByText(wizard.doneTitle, { exact: true })).toHaveCount(0);
      await expect(current).toBeVisible();
      await expect(page.locator("header .sync-pill")).toContainText("50%");
      desktop.send({ type: "session_graph_progress", payload: progress("run-2", "done") });
      await expect(dialog.getByText(wizard.doneTitle, { exact: true })).toBeVisible();
    } finally { hold.release(); }
  });
}

test("fast WS completion stays terminal when the start POST returns later", async ({ desktop, page }) => {
  const hold = gate();
  desktop.http.set("POST " + sync, async () => {
    await hold.wait;
    return { json: { started: true, run_id: "run-2" } };
  });
  desktop.http.set("GET " + poll, () => ({ json: { syncing: true, progress: active } }));
  try {
    const dialog = await startWizard(desktop);
    await expect.poll(() => desktop.requests.filter(r => r === "POST " + sync)).toHaveLength(1);
    // The wizard may keep its selection screen until it knows the POST's run ID.
    desktop.send({ type: "session_graph_progress", payload: progress("run-2", "done") });
    await expect(page.locator("html")).toHaveAttribute("data-last-sync", "run-2/done");
    await settle(page);
    const done = dialog.getByText(wizard.doneTitle, { exact: true });
    const late = page.waitForResponse(r => r.url().endsWith(sync));
    hold.release();
    await (await late).finished();
    await settle(page);
    await expect(done).toBeVisible();
    await expect(button(dialog, wizard.resyncBtn)).toBeEnabled();
    await expect(page.locator("header .sync-pill")).toHaveCount(0);
    expect(desktop.requests.filter(r => r === "GET " + poll)).toEqual([]);
  } finally { hold.release(); }
});
