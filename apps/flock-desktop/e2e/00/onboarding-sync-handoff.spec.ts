import { expect, test, type Desktop } from "../shared/desktop";
import { settle } from "../shared/navigation";
import { button, graphPath, setupWizard, wizard } from "../shared/pr7Scenario";
import { getMessages } from "../../src/i18n";

const ob = getMessages("en").onboarding;
const discover = "GET " + graphPath + "/discover";
const discoveries = (desktop: Desktop) => desktop.requests.filter(path => path === discover);

async function firstRun(desktop: Desktop, action: "finish" | "skip" | "close") {
  const { page } = desktop;
  setupWizard(desktop);
  // Desktop.open waits for the accessible main region, which Radix hides while
  // a modal is open. Drive the first-run dialogs concurrently with that wait.
  await Promise.all([
    desktop.open({ onboarding: true, preferences: { locale: "en" } }),
    (async () => {
      const guide = page.getByRole("dialog").filter({ has: page.getByRole("tablist", { name: ob.dialogAria }) });
      await expect(guide).toBeVisible();
      await expect.poll(() => desktop.requests.includes("GET " + graphPath + "/setup")).toBe(true);
      expect(discoveries(desktop)).toHaveLength(0);
      if (action === "finish") {
        await guide.getByRole("tab").last().click();
        await button(guide, ob.finishBtn).click();
      } else if (action === "skip") await button(guide, ob.skipBtn).click();
      else await guide.locator(".modal-header button").click();
      await expect(guide).toHaveCount(0);
      const sync = page.getByRole("dialog", { name: wizard.title });
      await expect(button(sync, wizard.startSyncBtn)).toBeEnabled();
      expect(discoveries(desktop)).toHaveLength(1);
      if (action === "close") await sync.locator(".modal-header button").click();
      else await button(sync.locator(".modal-footer"), wizard.skipBtn).click();
      await expect(sync).toHaveCount(0);
    })(),
  ]);
}

for (const action of ["finish", "skip", "close"] as const) {
  test("onboarding " + action + " hands off once and dismissed sync stays closed on reconnect", async ({ desktop, page }) => {
    await firstRun(desktop, action);
    await settle(page);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    expect(await page.evaluate(() => localStorage.getItem("flock.desktop.onboardingCompleted.v1"))).toBe("1");
    const opens = desktop.socketOpens;
    const refreshed = page.waitForResponse(r => r.url().endsWith(graphPath + "/setup"));
    await desktop.disconnect();
    await expect.poll(() => desktop.socketOpens).toBe(opens + 1);
    await (await refreshed).finished();
    await settle(page);
    expect(discoveries(desktop)).toHaveLength(1);
    expect(desktop.requests).not.toContain("POST " + graphPath + "/sync");
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });
}
