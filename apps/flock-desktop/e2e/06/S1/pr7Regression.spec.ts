import type { Locator, Page } from "@playwright/test";
import { expect, test, type Desktop } from "../../shared/desktop";
import { settle, visit } from "../../shared/navigation";
import { gate, MemoryScenario, peerB, queryPath, reviewGoal, roomB, type Boundary } from "../../shared/pr7Scenario";
import { getMessages } from "../../../src/i18n";
import type { UpdateCheckResult } from "../../../src/types";
import { peer, room } from "../../../tests/ui/shared/data";

const { app, sessiongraph: sg, settings, goals } = getMessages("en");
const enabled = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  (process.env.VITE_FLOCK_UI_SESSIONGRAPH ?? "1") === "1";
const operations = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  process.env.VITE_FLOCK_UI_OPERATIONS === "1";
const button = (root: Page | Locator, name: string) => root.getByRole("button", { name, exact: true });
const pane = (page: Page) => page.locator(".gm-inspector-pane");
const transcript = (page: Page) => pane(page).locator(".gm-transcript");
const earlier = (page: Page) => button(pane(page), sg.loadEarlierBtn);
const more = (page: Page) => pane(page).locator(".gm-inspector-footer button");
const cards = (page: Page) => page.locator(".gm-recall-card");

async function openMemory(desktop: Desktop, boundary: Boundary = "normal") {
  const scenario = new MemoryScenario(desktop, boundary);
  await desktop.open({ preferences: { locale: "en" } });
  await button(desktop.page, app.tabs.sessiongraph.nav).click();
  await expect(desktop.page.locator(enabled ? ".gm-workbench" : "[data-query-layout]")).toBeVisible();
  return scenario;
}

async function search(page: Page, query = "build") {
  await page.getByPlaceholder(sg.searchPlaceholder).fill(query);
  await button(page, sg.searchBtn).click();
}

async function inspect(desktop: Desktop, boundary: Boundary = "normal", width = 1440) {
  const { page } = desktop;
  await page.setViewportSize({ width, height: 900 });
  const scenario = await openMemory(desktop, boundary);
  await search(page);
  await expect(cards(page)).toHaveCount(1);
  if (width <= 1020) await cards(page).first().click();
  await expect(transcript(page)).toContainText("Local anchor");
  return scenario;
}

async function choose(page: Page, label: string, option: string) {
  await page.getByRole("combobox", { name: label, exact: true }).click();
  await page.getByRole("option", { name: option }).click();
}

async function share(desktop: Desktop) {
  const { page } = desktop;
  const scenario = await inspect(desktop);
  await button(cards(page), sg.sendToCollabBtn).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  return {
    scenario, dialog, submit: button(dialog, sg.sendSubmitBtn), note: dialog.locator("textarea"),
    roomPicker: dialog.getByRole("combobox", { name: sg.sendSelectRoomLabel }),
  };
}

async function checkDelivered(page: Page, scenario: MemoryScenario, note: string) {
  const sent = scenario.sent.at(-1)!;
  expect(sent.roomId).toBe(roomB.id);
  expect(sent.body.content).toContain(note);
  expect(sent.body.content).toContain("Local build digest");
  const read = page.waitForResponse(r => r.request().method() === "GET" &&
    new URL(r.url()).pathname === "/api/v1/rooms/room-b/messages");
  await button(page, sg.sendToastOpenRoom).click();
  const response = await read;
  expect((await response.json()).messages.at(-1)).toMatchObject({ room_id: roomB.id, content: sent.body.content });
  const main = page.getByRole("main");
  await expect(main.getByText(note, { exact: false })).toBeVisible();
  await expect(main).toContainText("Review channel ready");
  await expect(main).toContainText("Local build digest");
  expect(scenario.history.get(room.id)).toHaveLength(1);
  expect(scenario.history.get(roomB.id)).toHaveLength(2);
}

async function reachable(control: Locator) {
  await expect(control).toBeVisible();
  await control.scrollIntoViewIfNeeded();
  await expect.poll(() => control.evaluate(el => {
    const rect = el.getBoundingClientRect();
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    const hit = document.elementFromPoint(x, y);
    return rect.left >= -1 && rect.right <= innerWidth + 1 && rect.height > 0 &&
      rect.top >= -1 && rect.bottom <= innerHeight + 1 && !!hit && el.contains(hit);
  })).toBe(true);
}

if (!enabled) {
  test("E07 real fallback route supports search and preview", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop);
    await expect(page.locator(".gm-workbench")).toHaveCount(0);
    await search(page);
    const result = page.locator("[data-query-row]");
    await expect(result).toHaveCount(1);
    await expect(result).toContainText("Local build digest");
    await result.locator("[data-anchor-trigger]").click();
    await expect(page.locator("[data-query-preview]")).toContainText("Local anchor");
    expect(scenario.queries.filter(r => r.operation === "session")).toHaveLength(1);
  });
} else {
  test("E02 open a result and page both ways through the inspector", async ({ desktop, page }) => {
    const scenario = await inspect(desktop, "normal", 900);
    await earlier(page).click();
    await expect(transcript(page)).toContainText("Earlier context");
    await more(page).click();
    await expect(transcript(page).locator(".gm-msg-seq")).toHaveText(["#8", "#9", "#10", "#11", "#12", "#13", "#14"]);
    await expect(transcript(page)).toContainText("Last context");
    await expect(earlier(page)).toHaveCount(0);
    await expect(more(page)).toHaveCount(0);
    expect(scenario.queries.filter(q => q.operation === "session")).toMatchObject([
      { around_seq: 12 }, { before_seq: 10 }, { start_seq: 13 },
    ]);
  });

  test("E03 same-sequence siblings remain distinct across both page merges", async ({ desktop, page }) => {
    await inspect(desktop, "siblings");
    const rows = transcript(page);
    await expect(rows.locator(".gm-msg-seq", { hasText: "#12" })).toHaveCount(3);
    await earlier(page).click();
    await expect(rows).toContainText("Earlier boundary");
    await more(page).click();
    await expect(rows).toContainText("Last context");
    for (const label of ["Local anchor", "Second sibling", "Third sibling"]) {
      await expect(rows.getByText(label, { exact: true })).toHaveCount(1);
    }
    await expect(rows.locator(".gm-msg-seq", { hasText: "#12" })).toHaveCount(3);
  });

  for (const operation of ["recall", "session"] as const) {
    test("E04 node B survives delayed node A " + operation, async ({ desktop, page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      const scenario = await openMemory(desktop);
      const hold = gate();
      const delayed = (r: { operation?: string; node?: string }) => r.operation === operation && r.node === "hub-e";
      scenario.beforeRead = async r => { if (delayed(r)) await hold.wait; };
      try {
        await choose(page, sg.nodeLabel, "East lab");
        await search(page);
        await expect.poll(() => scenario.queries.some(delayed)).toBe(true);
        await choose(page, sg.nodeLabel, "West lab");
        await expect(cards(page)).toContainText("West lab build digest");
        await expect(transcript(page)).toContainText("West lab anchor");
        const late = page.waitForResponse(r => r.url().endsWith(queryPath) && delayed(r.request().postDataJSON()));
        hold.release();
        await (await late).finished();
        await settle(page);
        await expect(cards(page)).toHaveCount(1);
        await expect(cards(page)).toContainText("West lab build digest");
        await expect(transcript(page)).toContainText("West lab anchor");
        await expect(page.getByText("East lab anchor")).toHaveCount(0);
      } finally {
        hold.release();
      }
    });
  }

  test("E05 refreshed destinations preserve the chosen room through send and readback", async ({ desktop, page }) => {
    const { scenario, submit, note, roomPicker } = await share(desktop);
    await choose(page, sg.sendSelectRoomLabel, roomB.title);
    await note.fill("Readback marker");
    scenario.refresh([{ ...room, title: "Renamed first" }, { ...roomB, title: "Renamed review" }], [peerB, peer]);
    await expect(roomPicker).toContainText("Renamed review");
    await submit.click();
    await expect.poll(() => scenario.sent.length).toBe(1);
    await checkDelivered(page, scenario, "Readback marker");
  });

  test("E06 failed send preserves draft and retry creates exactly one message", async ({ desktop, page }) => {
    const { scenario, dialog, submit, note, roomPicker } = await share(desktop);
    scenario.failOnce = true;
    await choose(page, sg.sendSelectRoomLabel, roomB.title);
    await note.fill("Retry marker");
    await submit.click();
    await expect(dialog.getByRole("alert")).toBeVisible();
    await expect(note).toHaveValue("Retry marker");
    await expect(roomPicker).toContainText(roomB.title);
    expect(scenario.history.get(roomB.id)).toHaveLength(1);
    await submit.click();
    await expect.poll(() => scenario.sent.length).toBe(2);
    expect(scenario.sent[1]).toEqual(scenario.sent[0]);
    await checkDelivered(page, scenario, "Retry marker");
  });

  test("F05 room removal blocks submission without redirecting the draft", async ({ desktop, page }) => {
    const { scenario, dialog, submit, note } = await share(desktop);
    await choose(page, sg.sendSelectRoomLabel, roomB.title);
    await note.fill("Keep room note");
    scenario.refresh([room], [peerB, peer]);
    await expect(submit).toBeDisabled();
    await expect(dialog.getByRole("alert")).toBeVisible();
    await expect(note).toHaveValue("Keep room note");
    await submit.click({ force: true });
    await settle(page);
    expect(scenario.sent).toHaveLength(0);
  });

  test("F05 peer refresh preserves selection and removal blocks send", async ({ desktop, page }) => {
    const { scenario, dialog, submit, note } = await share(desktop);
    await button(dialog, sg.sendModePeer).click();
    const chips = dialog.locator(".gm-send-peer-chip");
    await chips.filter({ hasText: peer.display_name }).click();
    await chips.filter({ hasText: peerB.display_name }).click();
    await note.fill("Keep peer note");
    scenario.refresh([roomB, room], [{ ...peerB, display_name: "Renamed reviewer" }, peer]);
    await expect(dialog.locator(".gm-send-peer-chip.active")).toHaveText([/Renamed reviewer/]);
    await expect(submit).toBeEnabled();
    scenario.refresh([roomB, room], [peer]);
    await expect(submit).toBeDisabled();
    await expect(dialog.getByRole("alert")).toBeVisible();
    await expect(note).toHaveValue("Keep peer note");
    await submit.click({ force: true });
    await settle(page);
    expect(scenario.sent).toHaveLength(0);
  });

  test("E08 select a goal, follow its blocker and navigate to its room", async ({ desktop, page }) => {
    new MemoryScenario(desktop);
    await desktop.open({ preferences: { locale: "en" } });
    await visit(page, "goals");
    const view = page.locator(".goals-view");
    await view.locator("aside").getByText(reviewGoal.goal.title, { exact: true }).click();
    await expect(view.getByRole("heading", { name: reviewGoal.goal.title })).toBeVisible();
    const nodes = view.locator(".goal-dag-node");
    await expect(nodes).toHaveCount(2);
    await nodes.filter({ hasText: "Review assets" }).click();
    const blocker = view.locator(".goal-dag-blocker");
    await expect(blocker).toContainText("prepare");
    await blocker.getByRole("button").click();
    await expect(nodes.filter({ hasText: "Prepare assets" })).toHaveAttribute("aria-pressed", "true");
    await button(view, goals.openRoomBtn).click();
    await expect(page.getByRole("main")).toContainText("Review channel ready");
  });

  test("E09 simulated update IPC shows failures and recovers after recheck", async ({ desktop, page }) => {
    let failure = false;
    const info: UpdateCheckResult = {
      currentVersion: "0.3.7", latestVersion: "0.3.8", hasUpdate: true, canInstallInApp: true,
      assetName: "fixture.msi", assetSize: 128, releaseUrl: "http://flock.test/release",
      downloadUrl: "http://flock.test/fixture", sha256Url: "http://flock.test/checksums",
    };
    desktop.native.set("check_app_update", () => {
      if (failure) throw new Error("Offline check failed");
      return info;
    });
    desktop.native.set("download_and_install_update", () => { throw new Error("Offline install failed"); });
    await desktop.open({ preferences: { locale: "en" } });
    await visit(page, "settings");
    const check = button(page, settings.update.checkBtn);
    await check.click();
    const section = page.locator("main section").filter({ has: check });
    await expect(section).toContainText("0.3.8");
    await button(section, settings.update.installBtn).click();
    if (operations) {
      await expect(section.getByRole("alert")).toContainText("Offline install failed");
    } else {
      await expect(page.getByText(/Offline install failed/)).toBeVisible();
    }
    expect(desktop.commands.filter(c => c === "download_and_install_update")).toHaveLength(1);
    failure = true;
    await check.click();
    if (operations) {
      await expect(section.getByRole("alert")).toContainText("Offline check failed");
    } else {
      await expect(page.getByText(/Offline check failed/)).toBeVisible();
    }
    failure = false;
    await check.click();
    if (operations) await expect(section.getByRole("alert")).toHaveCount(0);
    await expect(section).toContainText("0.3.8");
    expect(desktop.commands.filter(c => c === "check_app_update").length).toBeGreaterThanOrEqual(3);
  });

  for (const width of [1440, 760]) {
    test("E10 populated inspector remains usable at width " + width, async ({ desktop, page }) => {
      await inspect(desktop, "siblings", width);
      await reachable(earlier(page));
      await earlier(page).click();
      await expect(transcript(page)).toContainText("Earlier context");
      await reachable(more(page));
      await more(page).click();
      await expect(transcript(page)).toContainText("Last context");
      await reachable(transcript(page).getByText("Third sibling", { exact: true }));
      const back = width > 1020 ? button(pane(page), sg.inspectorCloseBtn) : button(pane(page), sg.inspectorBackBtn);
      await reachable(back);
      await back.click();
      await expect(cards(page)).toBeVisible();
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1)).toBe(true);
    });
  }

  test("Q01 empty and failed recall are distinct and both permit retry", async ({ desktop, page }) => {
    await openMemory(desktop);
    await search(page, "empty");
    await expect(page.getByText(sg.noResults.replace("{query}", "empty"))).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
    await search(page, "offline-error");
    await expect(page.locator(".gm-notice-bar.error")).toContainText("Recall unavailable");
    await expect(cards(page)).toHaveCount(0);
    await search(page);
    await expect(cards(page)).toContainText("Local build digest");
  });

  for (const boundary of ["ambiguous", "overlap"] as const) {
    const ambiguous = boundary === "ambiguous";
    test((ambiguous ? "F10A" : "F10B") + " cross-page " + boundary, async ({ desktop, page }) => {
      const scenario = await inspect(desktop, boundary);
      const rows = transcript(page);
      await more(page).click();
      await expect(rows).toContainText(ambiguous ? "Unambiguous sibling" : "Later sibling");
      await test.step("data integrity", async () => {
        await expect.soft(rows.locator(".gm-msg-seq")).toHaveText(ambiguous
          ? ["#10", "#11", "#12", "#12", "#12"]
          : ["#10", "#11", "#12", "#13", "#13", "#14"]);
        for (const text of ambiguous ? ["Unambiguous sibling"] : ["Later context", "Later sibling", "Last context"]) {
          await expect.soft(rows.getByText(text, { exact: true })).toHaveCount(1);
        }
      });
      await test.step("duplicate handling", async () => {
        await expect.soft(rows.getByText("Local anchor", { exact: true })).toHaveCount(ambiguous ? 2 : 1);
      });
      await test.step("termination behavior", async () => {
        await settle(page);
        await expect.soft(more(page)).toHaveCount(0);
        expect.soft(scenario.queries.filter(r => r.operation === "session")).toHaveLength(2);
        if (ambiguous) {
          const warning = pane(page).locator(".gm-inspector-error, [role=alert]");
          await expect.soft(warning).toBeVisible();
          await expect.soft(warning).toContainText(/replay|ambiguous|overlap|cursor|continuation|cannot continue/i);
          await expect.soft(warning.getByRole("button")).toBeEnabled();
        } else {
          await expect.soft(pane(page).locator(".gm-inspector-error")).toHaveCount(0);
        }
      });
    });
  }
}
