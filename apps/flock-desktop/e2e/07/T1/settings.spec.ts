import { expect, test } from "../../shared/desktop";
import { visit } from "../../shared/navigation";
import { getMessages } from "../../../src/i18n";

test("settings renders a mocked update without contacting a real release", async ({ desktop, page }) => {
  desktop.native.set("check_app_update", () => ({
    currentVersion: "0.3.7-beta.1",
    latestVersion: "0.3.8",
    hasUpdate: true,
    releaseUrl: "https://example.invalid/flock-release",
    notes: "Synthetic release notes",
    assetName: "Flock-Desktop-synthetic.msi",
    assetSize: 2 * 1024 * 1024,
    downloadUrl: "https://example.invalid/flock-download",
    sha256Url: "https://example.invalid/SHA256SUMS.txt",
    canInstallInApp: true,
  }));

  await desktop.open();
  await visit(page, "settings");
  const t = getMessages("en").settings;

  await page.getByRole("button", { name: t.update.checkBtn, exact: true }).click();
  const latestVersion = page.locator("span")
    .filter({ hasText: t.update.latestVersionLabel })
    .getByText("v0.3.8", { exact: true });
  await expect(latestVersion).toBeVisible();
  const updateSection = page.getByRole("main").locator("section")
    .filter({ hasText: t.update.title })
    .filter({ hasText: "Flock-Desktop-synthetic.msi" });
  await expect(updateSection).toHaveCount(1);
  await expect(updateSection).toContainText("Flock-Desktop-synthetic.msi (2.00 MiB)");
  await expect(page.getByRole("button", { name: t.update.installBtn, exact: true })).toBeVisible();
  expect(desktop.commands).toContain("check_app_update");
  expect(desktop.commands).not.toContain("download_and_install_update");
});

test("reset preferences requires confirmation and returns focus when cancelled", async ({ desktop, page }) => {
  await desktop.open();
  await visit(page, "settings");
  const t = getMessages("en").settings;
  const reset = page.getByRole("button", { name: t.resetDefaults, exact: true });

  await reset.click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toBeVisible();
  await expect(dialog.getByText("Reset appearance settings?", { exact: true })).toBeVisible();
  await dialog.getByRole("button", { name: "Keep current settings", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  await expect(reset).toBeFocused();
});

test("both system preview halves match the applied colors as the system changes", async ({ desktop, page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await desktop.open({ preferences: { locale: "zh-CN", uiStyle: "instrument", theme: "system" } });
  await visit(page, "settings");

  const root = page.locator("html");
  const system = getMessages("zh-CN").settings.themeNames.system;
  const halves = page.getByRole("main").getByRole("button")
    .filter({ has: page.getByText(system, { exact: true }) })
    .locator("[data-layout], .theme-preview-half");
  await expect(halves).toHaveCount(2);
  const colors = (node: Element) => {
    const css = getComputedStyle(node);
    return [
      css.backgroundColor,
      ...["--bg-canvas", "--text-primary", "--accent-primary"].map(key => css.getPropertyValue(key).trim()),
    ];
  };
  const light = await halves.first().evaluate(colors);
  const dark = await halves.last().evaluate(colors);
  expect(dark).not.toEqual(light);

  const preferences = () => page.evaluate(() => JSON.parse(localStorage.getItem("flock.desktop.preferences.v1")!));
  const initial = await preferences();
  expect(initial).toMatchObject({ uiStyle: "instrument", theme: "system" });
  for (const mode of ["light", "dark", "light"] as const) {
    await page.emulateMedia({ colorScheme: mode });
    await expect(root).toHaveAttribute("data-theme", mode);
    await expect(root).toHaveAttribute("data-ui-style", "instrument");
    const actual = await root.evaluate(colors);
    expect(actual.every(Boolean)).toBe(true);
    expect(actual).toEqual(mode === "light" ? light : dark);
    expect(await halves.first().evaluate(colors)).toEqual(light);
    expect(await halves.last().evaluate(colors)).toEqual(dark);
    expect(await preferences()).toEqual(initial);
  }
});
