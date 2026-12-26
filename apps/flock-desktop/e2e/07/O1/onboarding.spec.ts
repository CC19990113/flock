import type { Page } from "@playwright/test";
import { expect, test, type Desktop } from "../../shared/desktop";
import { settle, visit } from "../../shared/navigation";
import { getMessages } from "../../../src/i18n";
import { onboardingMessages } from "../../../src/features/onboarding/messages";

const t = getMessages("en");
const ob = t.onboarding;

function guide(page: Page, name = ob.dialogAria) {
  return page.getByRole("dialog").filter({ has: page.getByRole("tablist", { name }) });
}

async function replay(page: Page) {
  const button = page.getByRole("button", { name: t.app.onboardingBtn, exact: true });
  if (!await button.isVisible()) {
    await page.getByRole("button", { name: "More actions", exact: true }).click();
  }
  await button.click();
  await expect(guide(page)).toHaveCount(1);
}

// The regular desktop fixture waits for an accessible main region, which is
// hidden from assistive technology while a first-run modal is open.
async function firstRun(desktop: Desktop, page: Page) {
  await desktop.open({ onboarding: true, web: "locked" });
  await page.getByLabel(t.app.webUnlockTitle, { exact: true }).fill("fixture");
  await page.getByRole("button", { name: t.app.webUnlockBtn, exact: true }).click();
  await expect(guide(page)).toBeVisible();
  await expect.poll(() => desktop.sockets.size).toBe(1);
}

test("O1 legacy handled marker suppresses auto-open and permits a single manual guide", async ({ desktop, page }) => {
  await desktop.open();
  await expect(guide(page)).toHaveCount(0);
  await replay(page);
  await guide(page).getByRole("button", { name: ob.skipBtn }).click();
  await expect(guide(page)).toHaveCount(0);
});

test.describe("O1 operations onboarding", () => {
  test.skip(process.env.VITE_FLOCK_UI_OPERATIONS !== "1", "Pending the 02c operations build and matching test flag");

  test("Escape, close and backdrop preserve the selected step and restore focus", async ({ desktop, page }) => {
    await firstRun(desktop, page);
    const dialog = guide(page);
    const tabs = dialog.getByRole("tab");
    await expect(tabs).toHaveCount(5);
    await tabs.first().focus();
    await page.keyboard.press("ArrowRight");
    await expect(tabs.nth(1)).toBeFocused();
    await expect(tabs.nth(1)).toHaveAttribute("aria-selected", "true");
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    expect(await page.evaluate(() => localStorage.getItem("flock.desktop.onboardingCompleted.v1"))).not.toBe("1");

    await visit(page, "settings");
    const trigger = page.getByRole("button", { name: t.settings.replayOnboarding });
    await trigger.click();
    await expect(tabs.nth(1)).toHaveAttribute("aria-selected", "true");
    await dialog.getByRole("button", { name: ob.nextBtn }).click();
    await dialog.getByRole("button", { name: onboardingMessages.en.close }).click();
    await expect(trigger).toBeFocused();
    await trigger.click();
    await expect(tabs.nth(2)).toHaveAttribute("aria-selected", "true");
    await page.mouse.click(5, 5);
    await expect(trigger).toBeFocused();
    await trigger.click();
    await expect(tabs.nth(2)).toHaveAttribute("aria-selected", "true");
  });

  test("the host restores the dismissed step after a reload", async ({ desktop, page }) => {
    await firstRun(desktop, page);
    const dialog = guide(page);
    const history = dialog.getByRole("tab", { name: ob.steps[3].navLabel });
    await history.click();
    await expect(history).toHaveAttribute("aria-selected", "true");
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await page.reload();
    await expect.poll(() => desktop.sockets.size).toBe(1);
    await settle(page);
    if (!await dialog.isVisible()) await replay(page);
    await expect(history).toHaveAttribute("aria-selected", "true");
  });

  for (const outcome of ["skip", "complete"] as const) {
    test(outcome + " stops automatic prompts after reload and allows a fresh replay", async ({ desktop, page }) => {
      await firstRun(desktop, page);
      const dialog = guide(page);
      const first = dialog.getByRole("tab").first();
      await first.focus();
      await page.keyboard.press(outcome === "skip" ? "ArrowRight" : "End");
      const index = outcome === "skip" ? 1 : 4;
      await expect(dialog.getByRole("tab").nth(index)).toHaveAttribute("aria-selected", "true");
      await dialog.getByRole("button", { name: outcome === "skip" ? ob.skipBtn : ob.finishBtn }).click();
      await expect(dialog).toHaveCount(0);
      await page.reload();
      await expect(page.getByRole("main")).toBeVisible();
      await expect(dialog).toHaveCount(0);
      await replay(page);
      await expect(first).toHaveAttribute("aria-selected", "true");
    });
  }

  test("a shortcut opens its page without completing the tour", async ({ desktop, page }) => {
    await firstRun(desktop, page);
    const dialog = guide(page);
    await dialog.getByRole("tab", { name: ob.steps[1].navLabel }).click();
    await dialog.getByRole("button", { name: ob.steps[1].actionLabel }).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.locator(".topbar-title")).toHaveText(t.app.tabs.harnesses.title);
    await replay(page);
    await expect(dialog.getByRole("tab").nth(1)).toHaveAttribute("aria-selected", "true");
  });

  test("Chinese xl guide keeps the primary action visible at compact height", async ({ desktop, page }) => {
    const zh = getMessages("zh-CN");
    await desktop.open({ preferences: { locale: "zh-CN", fontSize: "xl", density: "compact" } });
    await visit(page, "settings");
    await page.getByRole("button", { name: zh.settings.replayOnboarding }).click();
    const dialog = guide(page, zh.onboarding.dialogAria);
    await page.setViewportSize({ width: 600, height: 413 });
    await dialog.getByRole("tab").last().click();
    await expect(dialog.getByRole("heading", { name: onboardingMessages["zh-CN"].steps[4].title })).toBeVisible();
    expect(await dialog.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    const finish = dialog.getByRole("button", { name: zh.onboarding.finishBtn });
    await expect(finish).toBeInViewport({ ratio: 1 });
    await finish.click();
    await expect(dialog).toHaveCount(0);
  });
});
