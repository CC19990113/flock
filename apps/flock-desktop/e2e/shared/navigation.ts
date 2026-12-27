import { expect, type Page } from "@playwright/test";
import { getMessages } from "../../src/i18n";
import type { Tab } from "../../tests/ui/shared/scenarios";

export async function visit(page: Page, tab: Tab) {
  const locale = await page.locator("html").getAttribute("lang");
  const meta = getMessages(locale === "zh-CN" ? "zh-CN" : "en").app.tabs[tab];
  const nav = page.locator("aside button, .topbar-nav button").filter({ hasText: meta.nav });
  await page.mouse.move(0, 0);
  await nav.filter({ visible: true }).click();
  await page.mouse.move(0, 0);
  await expect(page.locator(".topbar-title")).toHaveText(meta.title);
  await settle(page);
}

export async function settle(page: Page) {
  await page.evaluate(async () => {
    await document.fonts.ready;
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
}
