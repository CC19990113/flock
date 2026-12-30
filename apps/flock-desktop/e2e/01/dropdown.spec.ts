import { test, expect } from "../shared/desktop";
import { getMessages } from "../../src/i18n";
import { message } from "../../tests/ui/shared/data";

test("01b room scope dropdown preserves focus, selection and native Tab order", async ({ desktop, page }) => {
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  const t = getMessages("en").rooms;
  if (await page.locator("[data-rooms-bento]").isVisible()) {
    await page.getByRole("button", { name: t.toggleMessageSearch, exact: true }).click();
  }
  const search = page.getByPlaceholder(t.searchPlaceholder);
  const scope = page.getByRole("combobox").filter({ hasText: t.searchAllRooms });
  await search.focus();
  await page.keyboard.press("Tab");
  await expect(scope).toBeFocused();
  await expect(scope).toHaveCSS("outline-width", "2px");
  await page.keyboard.press("ArrowDown");
  const list = page.getByRole("listbox");
  await expect(list).toBeVisible();
  await page.keyboard.press("End");
  const option = list.getByRole("option", { name: t.searchCurrentRoom });
  await expect(option).toHaveAttribute("data-highlighted", "true");
  await expect(option).toHaveAttribute("aria-selected", "false");
  await page.keyboard.press("Escape");
  await expect(list).toHaveCount(0);
  await expect(scope).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(list).toBeVisible();
  await page.keyboard.press("Shift+Tab");
  await expect(search).toBeFocused();
  await expect(list).toHaveCount(0);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(list).toBeVisible();
  await page.keyboard.press("End");
  await page.keyboard.press("Enter");
  await expect(list).toHaveCount(0);
  await expect(page.getByRole("combobox").filter({ hasText: t.searchCurrentRoom })).toBeFocused();
});
