import { expect, test, type Desktop } from "../../shared/desktop";
import { app, button, choose, feed, openMemory, pane, partialHubs, rows, sg, submit } from "../../shared/pr7Scenario";
import { warning } from "../../../tests/ui/06/S1/cases";

async function federated(desktop: Desktop, mode: "recall" | "search" = "recall") {
  const scenario = await openMemory(desktop, { remotePlan: partialHubs });
  await choose(desktop.page, sg.nodeLabel, sg.nodeAll);
  await submit(desktop.page, "build", mode);
  await expect(rows(desktop.page, mode)).toHaveCount(2);
  return scenario;
}

test("node all retains healthy results and displays the structured partial failure", async ({ desktop, page }) => {
  const scenario = await federated(desktop);
  expect(scenario.requests("recall")).toEqual([{ operation: "recall", query: "build", node: "all", limit: 20, offset: 0 }]);
  const result = scenario.exchanges.find(x => x.operation === "recall" && x.url.endsWith("/query")
    && (x.body as { query: string }).query === "build");
  expect(result?.response).toMatchObject({
    status: 200, json: { degraded: true, remoteErrors: [warning], cards: [
      { nodeId: "hub-e", peerPrefix: "east" }, { nodeId: "hub-w", peerPrefix: "west" },
    ] },
  });
  await expect(feed(page).getByText(sg.degradedBadge, { exact: true })).toBeVisible();
  await expect(feed(page).locator(".gm-remote-warn")).toContainText("South: timeout");
  await expect(rows(page).locator(".pill.teal")).toHaveText(["East lab (east)", "West lab (west)"]);
});

test("switching to the recovered hub clears degradation and binds the preview to its ID", async ({ desktop, page }) => {
  const scenario = await federated(desktop);
  await expect(feed(page).locator(".gm-remote-warn")).toBeVisible();
  await choose(page, sg.nodeLabel, "South (south)");
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page)).toContainText("South build digest");
  await expect(pane(page)).toContainText("South anchor");
  expect(scenario.requests("recall").at(-1)?.node).toBe("south");
  expect(scenario.requests("session").at(-1)?.node).toBe("hub-s");
  await expect(feed(page).locator(".gm-remote-warn")).toHaveCount(0);
  await expect(feed(page).getByText(sg.degradedBadge)).toHaveCount(0);
});

for (const mode of ["recall", "search"] as const) {
  test(mode + " keeps equal session IDs isolated across hub tags and caches", async ({ desktop, page }) => {
    const scenario = await federated(desktop, mode);
    const inspector = pane(page);
    for (const [step, index] of [0, 1, 0].entries()) {
      const name = index ? "West lab" : "East lab";
      if (step > 0) await rows(page, mode).nth(index).click();
      await expect(inspector.locator(".gm-transcript")).toContainText(name + " anchor");
      await inspector.getByRole("tab", { name: sg.inspectorTabFiles }).click();
      await expect(inspector.locator(".gm-session-file-path")).toHaveText("/demo/" + name + "-shared.ts");
      await inspector.getByRole("tab", { name: sg.inspectorTabLineage }).click();
      await expect(inspector.locator(".gm-lineage-card .gm-card-title"))
        .toHaveText([name + " parent shared", name + " child shared"]);
    }
    expect(scenario.requests("session").map(q => q.node)).toEqual(["hub-e", "hub-w", "hub-e"]);
    for (const op of ["trace", "touched"] as const) {
      expect(scenario.requests(op).map(q => [q.node, q.session_id])).toEqual([["hub-e", "shared"], ["hub-w", "shared"]]);
    }
    await choose(page, sg.nodeLabel, sg.nodeLocal);
    await expect(rows(page, mode)).toHaveCount(1);
    await expect(rows(page, mode).locator(".pill.teal")).toHaveCount(0);
    await expect(pane(page).locator(".gm-transcript")).toContainText("Local anchor");
    expect(scenario.requests("session").at(-1)?.node ?? "local").toBe("local");
  });
}

/** Wave-3 fail-first: the current warning is plain text without a per-hub action. */
test("Retry fetches only South and merges the recovered row once", async ({ desktop, page }) => {
  const scenario = await federated(desktop);
  const panel = feed(page).locator(".gm-remote-warn").filter({ hasText: warning.displayName });
  await expect(panel).toContainText(warning.error);
  await button(panel, app.retry).click();
  await expect(rows(page)).toHaveCount(3);
  expect(scenario.requests("recall").map(q => q.node)).toEqual(["all", "hub-s"]);
  for (const name of ["East lab", "West lab", "South"]) {
    await expect(rows(page).filter({ hasText: name + " build digest" })).toHaveCount(1);
  }
  await expect(panel).toHaveCount(0);
  await expect(feed(page).getByText(sg.degradedBadge)).toHaveCount(0);
});
