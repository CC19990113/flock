import { writeFile } from "node:fs/promises";
import { test, expect } from "../shared/desktop";
import { visit } from "../shared/navigation";
import { primary, inspectPage } from "../shared/audit";
import { scenarios, tabs, type Tab } from "../../tests/ui/shared/scenarios";
import { message } from "../../tests/ui/shared/data";

test.describe.configure({ mode: "parallel" });

for (const { id, preferences, viewport } of scenarios) {
  test(id, async ({ desktop, page }, info) => {
    await page.setViewportSize(viewport);
    await desktop.open({ preferences });
    const html = page.locator("html");
    await expect(html).toHaveAttribute("lang", preferences.locale);
    await expect(html).toHaveAttribute("data-ui-style", preferences.uiStyle);
    await expect(html).toHaveAttribute("data-theme", preferences.theme);
    await expect(page.getByText(message.content, { exact: true })).toBeVisible();
    const pages: Partial<Record<Tab, string[]>> = {};
    for (const tab of tabs) {
      await test.step(tab, async () => {
        await visit(page, tab);
        if (tab === "logs") await expect(page.locator(".logs-row").first()).toBeVisible();
        const action = primary(page, tab, preferences.locale);
        const findings = await inspectPage(page, action);
        pages[tab] = findings;
        if (findings.length) {
          await page.screenshot({ path: info.outputPath(tab + ".png"), animations: "disabled" });
        }
      });
    }
    const file = info.outputPath("findings.json");
    await writeFile(file, JSON.stringify({ id, pages }, null, 2));
    await info.attach("findings", { path: file, contentType: "application/json" });
    // Complete the other tabs even when a page has open product bugs.
    const summary = Object.entries(pages).flatMap(([tab, issues]) =>
      [...new Set(issues.map(issue => issue.split(":").slice(0, 2).join(":")))]
        .map(rule => tab + " " + rule));
    expect(summary, "See findings.json for selectors").toEqual([]);
  });
}
