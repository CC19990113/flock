import { expect, test } from "../../shared/desktop";
import { settle } from "../../shared/navigation";
import { app, button, choose, inspect, pane, peerB, roomB, rows, sg } from "../../shared/pr7Scenario";
import { peer } from "../../../tests/ui/shared/data";

test("Files is lazy, removes device paths, and reuses the session result", async ({ desktop, page }) => {
  const scenario = await inspect(desktop);
  const inspector = pane(page);
  const files = inspector.getByRole("tab", { name: sg.inspectorTabFiles });
  expect(scenario.requests("touched")).toEqual([]);
  await files.click();
  const paths = inspector.getByTitle("/demo/Local-shared.ts");
  await expect(paths).toHaveText(["/demo/Local-shared.ts"]);
  await expect(inspector).not.toContainText("/dev/null");
  await expect(files.getByText("1", { exact: true })).toHaveText("1");
  await inspector.getByRole("tab", { name: sg.inspectorTabContext }).click();
  await expect(paths).toHaveCount(0);
  await files.click();
  await expect(paths).toHaveText(["/demo/Local-shared.ts"]);
  expect(scenario.requests("touched")).toEqual([{ operation: "touched", session_id: "shared", limit: 60 }]);
});

test("Lineage reads depth three on demand, caches the tree and follows a descendant", async ({ desktop, page }) => {
  const scenario = await inspect(desktop);
  const inspector = pane(page);
  const lineage = inspector.getByRole("tab", { name: sg.inspectorTabLineage });
  expect(scenario.requests("trace")).toEqual([]);
  await lineage.click();
  await expect(inspector.locator(".gm-lineage-card").getByText(/^Local (parent|child) shared$/)).toHaveText(["Local parent shared", "Local child shared"]);
  await inspector.getByRole("tab", { name: sg.inspectorTabContext }).click();
  await lineage.click();
  await expect(lineage.getByText("2", { exact: true })).toHaveText("2");
  expect(scenario.requests("trace")).toEqual([{ operation: "trace", session_id: "shared", depth: 3 }]);
  await inspector.getByRole("button", { name: /Local child shared/ }).click();
  await expect(inspector.getByRole("tabpanel")).toContainText("Local anchor child-shared");
  expect(scenario.requests("session").at(-1)).toMatchObject({ session_id: "child-shared", start_seq: 0 });
});

const raw = JSON.stringify({ command: "demo", session: "shared", hub: "Local" }, null, 2);

test("failed event retries once then collapse and expand use the cached event", async ({ desktop, page }) => {
  const scenario = await inspect(desktop, { failOnce: { event: 503 } });
  const inspector = pane(page);
  const expand = button(inspector, sg.expandToolBtn);
  const detail = inspector.locator(".gm-raw-pre");
  expect(scenario.requests("event")).toHaveLength(0);
  await expand.click();
  await expect(inspector.locator(".gm-inspector-error")).toContainText("event unavailable");
  await button(inspector, app.retry).click();
  await expect(detail).toHaveText(raw);
  await button(inspector, sg.collapseToolBtn).click();
  await expect(detail).toHaveCount(0);
  await expand.click();
  await expect(detail).toHaveText(raw);
  const request = { operation: "event", session_id: "shared", seq: 11 };
  expect(scenario.requests("event")).toEqual([request, request]);
  expect(scenario.exchanges.filter(x => x.operation === "event").map(x => x.response?.status)).toEqual([503, 200]);
});

test("clipboard receives the full session ID, message, raw JSON and exported Markdown", async ({ desktop, page }) => {
  const copied: string[] = [];
  await page.exposeFunction("recordCopy", (value: string) => { copied.push(value); });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true, value: { writeText: (window as unknown as { recordCopy: (s: string) => Promise<void> }).recordCopy },
    });
  });
  await inspect(desktop);
  const inspector = pane(page);
  await button(inspector, sg.copySessionTooltip).click();
  await inspector.locator(".gm-msg").filter({ hasText: "Local anchor" }).getByTitle(sg.copyMsgTooltip).click();
  await button(inspector, sg.expandToolBtn).click();
  await button(inspector, sg.copyRawBtn).click();
  await inspector.getByTitle(sg.copyMarkdownBtn).click();
  const markdown = [
    "# Local record", "- source: `claude`", "- session_id: `shared`", "- workspace: `/demo`",
    "- window: `seq 10..16` (41 chars)", "", "### assistant (#10)", "Opening context", "",
    "### tool (#11)", "> Window context", "", "### assistant (#12)", "Local anchor",
  ].join("\n");
  await expect.poll(() => copied).toEqual(["shared", "Local anchor", raw, markdown]);
});

for (const room of [true, false]) {
  test("explicit auto strategy for both selected peers in " + (room ? "room" : "new discussion"), async ({ desktop, page }) => {
    const scenario = await inspect(desktop);
    await pane(page).locator(".gm-send-header-btn").click();
    const dialog = page.getByRole("dialog", { name: sg.sendDialogTitle });
    if (room) await choose(page, sg.sendSelectRoomLabel, roomB.title);
    else await button(dialog, sg.sendModePeer).click();
    await dialog.getByRole("group", { name: sg.sendSelectPeersLabel }).getByRole("button", { pressed: false }).click();
    await expect(dialog.getByRole("group", { name: sg.sendSelectPeersLabel }).getByRole("button", { pressed: true })).toHaveCount(2);
    await dialog.locator("textarea").fill("Review these findings");
    const preview = await dialog.getByRole("region", { name: sg.sendPreviewLabel }).innerText();
    expect(preview).toContain("Review these findings");
    expect(preview).toContain("Local anchor");
    await button(dialog, sg.sendSubmitBtn).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByRole("status").filter({ hasText: sg.sendToastOpenRoom })).toBeVisible();
    expect(scenario.sent).toHaveLength(1);
    const sent = scenario.sent[0];
    expect(sent.roomId).toBe(room ? roomB.id : undefined);
    expect(sent.body.content).toBe(preview);
    expect(sent.body.from_peer).toBe("human");
    expect(sent.body.targets).toEqual([peer, peerB].map(p => ({ peer_id: p.id, session_strategy: { kind: "auto" } })));
  });
}

test("Cancel discards the draft without a send request", async ({ desktop, page }) => {
  const scenario = await inspect(desktop);
  await button(rows(page), sg.sendToCollabBtn).click();
  const dialog = page.getByRole("dialog", { name: sg.sendDialogTitle });
  await expect(dialog.getByRole("region", { name: sg.sendPreviewLabel })).toContainText("Local build digest");
  await dialog.locator("textarea").fill("Not for delivery");
  await button(dialog, sg.cancelBtn).click();
  await expect(dialog).toHaveCount(0);
  await settle(page);
  expect(scenario.sent).toEqual([]);
  expect(desktop.requests.filter(path => /^POST .*\/messages$/.test(path))).toEqual([]);
});

for (const kind of ["new", "existing"] as const) {
  /** Wave-3 fail-first: the strategy controls are provided by the send API branch. */
  test("send uses the explicitly selected " + kind + " session strategy", async ({ desktop, page }) => {
    const scenario = await inspect(desktop);
    await button(rows(page), sg.sendToCollabBtn).click();
    const dialog = page.getByRole("dialog", { name: sg.sendDialogTitle });
    const choice = button(dialog, kind === "new" ? "New session" : "Existing session");
    await choice.click();
    await expect(choice).toHaveAttribute("aria-pressed", "true");
    if (kind === "new") {
      await dialog.getByLabel("Session working directory (optional)").fill(" /demo ");
      await dialog.getByLabel("Session title (optional)").fill(" Build review ");
    } else {
      await dialog.getByLabel("Existing session ID", { exact: true }).fill(" shared ");
    }
    await button(dialog, sg.sendSubmitBtn).click();
    await expect(dialog).toHaveCount(0);
    expect(scenario.sent).toHaveLength(1);
    const strategy = kind === "new"
      ? { kind, cwd: "/demo", title: "Build review" } : { kind, session_id: "shared" };
    expect(scenario.sent[0].body.targets).toEqual([{ peer_id: peer.id, session_strategy: strategy }]);
  });
}
