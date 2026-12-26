import { expect, type Page } from "@playwright/test";
import { command } from "../../tests/ui/shared/data";
import type { Desktop } from "../shared/desktop";
import { settle } from "../shared/navigation";

export const operations = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  process.env.VITE_FLOCK_UI_OPERATIONS === "1";

export async function oldestOf600(page: Page) {
  const list = page.getByRole("main").getByRole("listbox");
  const more = list.getByRole("button");
  for (const count of [200, 400]) {
    await expect(more).toContainText(count + "/600");
    await more.click();
  }
  await expect(more).toHaveCount(0);
  await list.press("End");
  await expect(list.getByRole("option", { selected: true })).toHaveAttribute("id", "log-row-log-1");
  await expect(list.locator("#log-row-log-1")).toBeInViewport();
  expect(await list.getByRole("option").count()).toBeLessThan(40);
  return list;
}

export async function pushAfterPaging(page: Page, desktop: Desktop) {
  const list = await oldestOf600(page);
  const detail = page.getByRole("main").getByText("$ flock status #1", { exact: true })
    .filter({ visible: true });
  await expect(detail).toHaveCount(2);
  desktop.send({ type: "command_logged", payload: command(601) });
  await list.evaluate(node => { node.scrollTop = 0; });
  await expect(list.getByRole("option").first()).toHaveAttribute("id", "log-row-log-601");
  await expect(list.locator("#log-row-log-601")).toHaveCount(1);
  await settle(page);
  await expect(list).toHaveAttribute("aria-activedescendant", "log-row-log-1");
  await expect(list.locator("#log-row-log-1")).toHaveCount(0);
  await expect(detail).toHaveCount(1);
  expect(desktop.socketOpens).toBe(1);
}
