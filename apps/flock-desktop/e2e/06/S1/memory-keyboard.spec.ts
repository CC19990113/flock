import { expect, test } from "../../shared/desktop";
import { settle } from "../../shared/navigation";
import { button, input, openMemory, pane, rows, sg, submit } from "../../shared/pr7Scenario";

const two = { 0: { ids: ["shared", "second"], truncated: false } };

test("Ctrl+K selects the complete draft and Escape clears it without submitting", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop);
  await input(page).fill("old draft");
  await rows(page, "timeline").locator("[data-memory-row]").focus();
  await page.keyboard.press("Control+k");
  await expect(input(page)).toBeFocused();
  await page.keyboard.type("build");
  await expect(input(page)).toHaveValue("build");
  await page.keyboard.press("Escape");
  await expect(input(page)).toHaveValue("");
  await expect(rows(page, "timeline")).toBeVisible();
  expect(scenario.requests("recall")).toEqual([]);
});

for (const mode of ["recall", "search", "timeline"] as const) {
  test(mode + " arrows traverse both rows and wrap in both directions", async ({ desktop, page }) => {
    const scenario = await openMemory(desktop, { offsetPlan: { [mode]: two } });
    if (mode !== "timeline") await submit(page, "build", mode);
    const cards = rows(page, mode);
    await expect(cards).toHaveCount(2);
    await cards.first().locator("[data-memory-row]").focus();
    if (mode === "timeline") await page.keyboard.press("ArrowDown");
    const title = pane(page).getByRole("tablist");
    await expect(title).toHaveAccessibleName("Local record");
    for (const [key, index] of [["ArrowDown", 1], ["ArrowDown", 0], ["ArrowUp", 1], ["ArrowUp", 0]] as const) {
      await page.keyboard.press(key);
      await expect(cards.nth(index).locator("[data-memory-row]")).toHaveAttribute("aria-current", "true");
      await expect(title).toHaveAccessibleName(index ? "Local record second" : "Local record");
    }
    await expect.poll(() => scenario.requests("session").map(q => q.session_id))
      .toEqual(["shared", "second", "shared", "second", "shared"]);
  });
}

/** Wave-3 fail-first: the global listener currently handles even consumed combobox arrows. */
test("Dropdown arrows and Escape do not move or dismiss the inspector", async ({ desktop, page }) => {
  const scenario = await openMemory(desktop, { offsetPlan: { recall: two } });
  await submit(page);
  await expect(pane(page)).toContainText("Local anchor");
  const source = page.getByRole("combobox", { name: sg.sourceLabel, exact: true });
  await source.click();
  const list = page.getByRole("listbox");
  await expect(list).toBeVisible();
  const original = await source.getAttribute("aria-activedescendant");
  await page.keyboard.press("ArrowDown");
  await expect.poll(() => source.getAttribute("aria-activedescendant")).not.toBe(original);
  await expect(source).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(list).toHaveCount(0);
  await settle(page);
  await expect(pane(page).getByRole("tablist")).toHaveAccessibleName("Local record");
  expect(scenario.requests("session")).toHaveLength(1);
});

for (const mode of ["recall", "search", "timeline"] as const) {
  for (const key of ["Enter", "Space"]) {
    test(key + " opens the focused " + mode + " card in a narrow layout", async ({ desktop, page }) => {
      const scenario = await openMemory(desktop, { offsetPlan: { [mode]: two } }, 760);
      if (mode !== "timeline") await submit(page, "build", mode);
      const second = rows(page, mode).nth(1).locator("[data-memory-row]");
      await second.focus();
      await expect(second).toBeFocused();
      expect(scenario.requests("session")).toHaveLength(0);
      await page.keyboard.press(key);
      await expect(pane(page).getByRole("tabpanel")).toContainText("Local anchor second");
      expect(scenario.requests("session").map(q => q.session_id)).toEqual(["second"]);
    });
  }
}

for (const action of ["Escape", "Back"] as const) {
  /** Wave-3 fail-first: closing must restore keyboard focus to the original result. */
  test(action + " returns focus to the invoking card", async ({ desktop, page }) => {
    await openMemory(desktop, { offsetPlan: { recall: two } }, 760);
    await submit(page);
    const second = rows(page).nth(1).locator("[data-memory-row]");
    await second.press("Enter");
    const back = button(pane(page), sg.inspectorBackBtn);
    await back.focus();
    await expect(back).toBeFocused();
    if (action === "Escape") await page.keyboard.press("Escape");
    else await back.press("Enter");
    await expect(pane(page)).toHaveCount(0);
    await expect(second).toBeVisible();
    await expect(second).toBeFocused();
  });
}
