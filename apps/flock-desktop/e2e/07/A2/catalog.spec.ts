import { expect, test } from "../../shared/desktop";
import { visit } from "../../shared/navigation";
import { harnesses, mcp, skills } from "../../../tests/ui/07/A2/cases";

test.describe("A2 shared catalog", () => {
  test.skip(process.env.VITE_FLOCK_UI_OPERATIONS !== "1", "Requires the operations build and page adapters");

  test("a narrow catalog opens one overview and returns to the selected row", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 740, height: 620 });
    desktop.http.set("GET /api/v1/skills/overview", () => ({ json: skills }));
    await desktop.open();
    await visit(page, "skills");
    const catalog = page.locator('[data-catalog="skill"]');
    const row = catalog.locator('[data-asset-key="skill:discovered:atlas"]');
    await row.focus();
    await page.keyboard.press("Enter");
    await expect(row).toHaveCount(0);
    await expect(catalog.locator("[data-asset-detail]")).toHaveAttribute("data-asset-detail", "skill:discovered:atlas");
    await expect(catalog.getByRole("group", { name: "Overview" })).toBeFocused();
    await catalog.getByRole("button", { name: "Back", exact: true }).press("Enter");
    await expect(row).toHaveAttribute("aria-current", "true");
    await expect(catalog.locator("[data-asset-detail]")).toHaveCount(0);
  });

  for (const uiStyle of ["graphite", "instrument", "ledger"] as const) {
    test(`${uiStyle} preserves filters, selection and view across the three asset pages`, async ({ desktop, page }) => {
      desktop.http.set("GET /api/v1/harnesses", () => ({ json: harnesses }));
      desktop.http.set("GET /api/v1/mcp/overview", () => ({ json: mcp }));
      desktop.http.set("GET /api/v1/skills/overview", () => ({ json: skills }));
      await desktop.open({ preferences: { uiStyle, locale: "en" } });
      for (const [tab, kind, query, status, key] of [
        ["harnesses", "harness", " Runner ", /^Applied /, "harness:gui"],
        ["mcp", "mcp", " AtLaS ", /^Unmanaged /, "mcp:discovered:atlas"],
        ["skills", "skill", " AtLaS ", /^Unmanaged /, "skill:discovered:atlas"],
      ] as const) {
        await visit(page, tab);
        const catalog = page.locator(`[data-catalog="${kind}"]`);
        const search = catalog.getByRole("searchbox");
        await expect(catalog.locator('[data-layout="list"]')).toBeVisible();
        await search.fill(query);
        await catalog.getByRole("radio", { name: status }).click();
        const rows = catalog.locator("[data-asset-key]");
        await expect(rows).toHaveCount(1);
        await expect(rows).toHaveAttribute("data-asset-key", key);
        await catalog.getByRole("radio", { name: "Cards" }).click();
        await expect(catalog.locator('[data-layout="cards"]')).toBeVisible();
        await expect(rows).toHaveAttribute("data-asset-key", key);
        await rows.focus();
        await page.keyboard.press("Enter");
        await expect(catalog.locator("[data-asset-detail]")).toHaveAttribute("data-asset-detail", key);
        if (await catalog.getByRole("button", { name: "Back", exact: true }).isVisible()) {
          await catalog.getByRole("button", { name: "Back", exact: true }).click();
        }
        await search.fill("no-such-catalog-result");
        await expect(rows).toHaveCount(0);
        await expect(catalog.locator("[data-asset-detail]")).toHaveCount(0);
        await catalog.getByRole("button", { name: "Clear filters" }).click();
        await expect(search).toHaveValue("");
        await expect(catalog.locator('[data-layout="cards"]')).toBeVisible();
      }
      await visit(page, "mcp");
      await expect(page.locator('[data-catalog="mcp"] [data-layout="cards"]')).toBeVisible();
    });
  }
});

test("removing a custom source names its path, supports cancellation and submits once", async ({ desktop, page }) => {
  const source = { id: "maps", kind: "mcp", label: "Atlas", path: "/mock/maps.json", custom: true, exists: true };
  const request = "DELETE /api/v1/assets/sources/mcp/maps";
  let removed = false;
  desktop.http.set("GET /api/v1/assets/sources", () => ({ json: removed ? [] : [source] }));
  desktop.http.set(request, () => {
    removed = true;
    return { json: { deleted: true } };
  });
  await desktop.open();
  await visit(page, "mcp");
  await page.getByRole("button", { name: "External Sources" }).click();
  const remove = page.getByRole("button", { name: "Remove Atlas" });
  const confirm = page.getByRole("alertdialog");
  await remove.click();
  await expect(confirm).toContainText(source.path);
  await page.keyboard.press("Escape");
  await expect(confirm).toHaveCount(0);
  await expect(remove).toBeFocused();
  expect(desktop.requests).not.toContain(request);
  await remove.click();
  await confirm.getByRole("button", { name: "Remove" }).evaluate(button => {
    (button as HTMLButtonElement).click();
    (button as HTMLButtonElement).click();
  });
  await expect(confirm).toHaveCount(0);
  await expect(remove).toHaveCount(0);
  expect(desktop.requests.filter(key => key === request)).toHaveLength(1);
});
