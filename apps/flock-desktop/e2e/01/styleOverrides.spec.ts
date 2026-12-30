import { expect, test, type Page } from "@playwright/test";
import { resolve } from "node:path";

const storageKey = "flock.desktop.styleOverrides.v1";

// Serve only the built UI. No daemon, session or real network is needed for appearance.
async function openDesktop(page: Page, overrides?: string) {
  await page.route("**/*", route => {
    const url = new URL(route.request().url());
    if (url.origin === "http://flock.test" && /^\/(?:assets\/[\w.-]+|favicon.png)?$/.test(url.pathname)) {
      return route.fulfill({ path: resolve("dist", url.pathname.slice(1) || "index.html") });
    }
    return route.abort();
  });
  await page.routeWebSocket(/.*/, socket => socket.close());
  await page.addInitScript(({ key, initial }) => {
    Object.assign(window, { __TAURI_INTERNALS__: { invoke: async () => null } });
    localStorage.setItem("flock.desktop.onboardingCompleted.v1", "1");
    if (!sessionStorage.getItem("opened")) {
      localStorage.setItem("flock.desktop.preferences.v1", JSON.stringify({ theme: "system", locale: "en" }));
      if (initial !== undefined) localStorage.setItem(key, initial);
      sessionStorage.setItem("opened", "1");
    }
  }, { key: storageKey, initial: overrides });
  await page.goto("http://flock.test");
  await expect(page.locator("html")).toHaveAttribute("data-ui-style", "flock");
}

test("font overrides win at startup and after a system theme change", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await openDesktop(page, JSON.stringify({
    version: 1, variables: { "--font-size-base": "17px" }, dark: { "--font-size-base": "18px" },
  }));
  await expect(page.locator("body")).toHaveCSS("font-size", "17px");
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("body")).toHaveCSS("font-size", "18px");
});

async function appearance(page: Page) {
  await page.keyboard.press("Control+,");
  const center = page.locator('[data-slot="settings-center"]');
  await center.getByRole("button", { name: "Appearance", exact: true }).click();
  return center;
}

test("ordinary properties apply to existing and newly mounted buttons", async ({ page }) => {
  await openDesktop(page, JSON.stringify({
    version: 1, rules: { button: { "letter-spacing": "3px", "border-radius": "2px" } },
  }));
  const center = await appearance(page);
  const compact = center.getByRole("radio", { name: "Compact", exact: true });
  await expect(compact).toHaveCSS("letter-spacing", "3px");
  await expect(compact).toHaveCSS("border-radius", "2px");
  await compact.click();
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await center.getByRole("button", { name: "General", exact: true }).click();
  await expect(center.getByRole("button", { name: "Reset", exact: true })).toHaveCSS("letter-spacing", "3px");
});

async function editor(page: Page) {
  const center = await appearance(page);
  const toggle = center.getByRole("button", { name: /Custom styles/ });
  if (await toggle.getAttribute("aria-expanded") === "false") await toggle.click();
  return center.getByRole("textbox", { name: "Style JSON" });
}

test("preview, cancel, save, remove one entry and reset keep current preferences", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await openDesktop(page);
  const input = await editor(page);
  const body = page.locator("body");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const raw = JSON.stringify({
    version: 1, variables: { "--font-size-base": "16px", "--tracking": "2px" },
    rules: { button: { "letter-spacing": "var(--tracking)" } },
  });
  await input.fill(raw);
  await button("Preview").click();
  await expect(body).toHaveCSS("font-size", "16px");
  await expect(button("Save styles")).toHaveCSS("letter-spacing", "2px");
  await page.keyboard.press("Escape");
  await expect(body).toHaveCSS("font-size", "13px");
  await expect(input).toHaveValue(raw);
  await button("Save styles").click();
  await page.reload();
  await expect(body).toHaveCSS("font-size", "16px");
  await expect(await editor(page)).toHaveValue(raw);
  await input.fill(JSON.stringify({ version: 1, variables: { "--font-size-base": "15px" } }));
  await button("Save styles").click();
  await expect(button("Reset styles")).not.toHaveCSS("letter-spacing", "2px");
  await expect(body).toHaveCSS("font-size", "15px");
  await button("Reset styles").click();
  await button("Remove styles").click();
  await expect(body).toHaveCSS("font-size", "13px");
  expect(await page.evaluate(key => localStorage.getItem(key), storageKey)).toBeNull();
});

test("a malformed saved document is repairable and rejected edits are atomic", async ({ page }) => {
  await openDesktop(page, "{");
  const input = await editor(page);
  await expect(input).toHaveValue("{");
  await expect(page.getByRole("alert").filter({ hasText: "Invalid JSON" })).toBeVisible();
  await input.fill(JSON.stringify({ version: 1, variables: { "--font-size-base": "14px" } }));
  const save = page.getByRole("button", { name: "Save styles", exact: true });
  await save.click();
  for (const [bad, path] of [
    [{ version: 2 }, "version"],
    [{ version: 1, light: [] }, "light"],
    [{ version: 1, variables: { "--font-size-base": "oops" } }, "--font-size-base"],
    [{ version: 1, rules: { "button[": { color: "red" } } }, "button["],
    [{ version: 1, rules: { button: { color: "bad color" } } }, "button.color"],
    [{ version: 1, dark: { "--wallpaper": 'image-set("remote.png" 1x)' } }, "--wallpaper"],
    [{ version: 1, rules: { body: { background: "url(https://example.invalid/pixel)" } } }, "body.background"],
    [{ version: 1, variables: { "--custom": "red; display:none" } }, "--custom"],
  ] as const) {
    await input.fill(JSON.stringify(bad));
    await save.click();
    await expect(page.getByRole("alert").filter({ hasText: path })).toBeVisible();
    await expect(page.locator("body")).toHaveCSS("font-size", "14px");
  }
  await page.reload();
  await expect(page.locator("body")).toHaveCSS("font-size", "14px");
});

test("the recovery shortcut disables even rules hiding the root", async ({ page }) => {
  const raw = JSON.stringify({ version: 1, rules: { "#root": { display: "none" } } });
  await openDesktop(page, raw);
  await expect(page.locator("#root")).toBeHidden();
  await page.keyboard.press("Control+Shift+Comma");
  await expect(page.locator("#root")).toBeVisible();
  await expect(await editor(page)).toHaveValue(raw);
  await page.getByRole("button", { name: "Reset styles" }).click();
  await page.getByRole("button", { name: "Remove styles" }).click();
  await page.reload();
  await expect(page.locator("#root")).toBeVisible();
});

test("the stock palette and keyboard focus survive density and color scheme changes", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await openDesktop(page);
  const center = await appearance(page);
  const root = page.locator("html");
  const value = (key: string) => root.evaluate((el, key) => getComputedStyle(el).getPropertyValue(key).trim(), key);
  expect(await value("--background")).toMatch(/oklch\((97\.02%|0?\.9702) 0 0\)/);
  await expect(root).toHaveCSS("font-size", "13px");
  expect(await value("--control-min-height")).toBe("36px");
  await center.getByRole("radio", { name: "Compact" }).click();
  expect(await value("--control-min-height")).toBe("32px");
  await page.keyboard.press("Tab");
  const focused = page.locator(":focus");
  await expect(focused).toHaveAccessibleName("Comfortable");
  expect(await focused.evaluate(el => {
    const style = getComputedStyle(el);
    return style.boxShadow !== "none" || style.outlineStyle !== "none";
  })).toBe(true);
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(root).toHaveAttribute("data-theme", "dark");
  expect(await value("--background")).toMatch(/oklch\((13%|0?\.13) 0?\.005 285\.82\)/);
  expect(await value("--control-min-height")).toBe("32px");
});

test("light and dark thumbnails preview their own overrides and revert on navigation", async ({ page }) => {
  await openDesktop(page);
  const input = await editor(page);
  await input.fill(JSON.stringify({
    version: 1, variables: { "--background": "#eeeeee" },
    dark: { "--background": "#121212" },
  }, null, 2));
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  const system = page.getByRole("button", { name: /^System Matches/ });
  await expect(system.locator('[data-theme="light"]')).toHaveCSS("background-color", "rgb(238, 238, 238)");
  await expect(system.locator('[data-theme="dark"]')).toHaveCSS("background-color", "rgb(18, 18, 18)");
  await page.getByRole("button", { name: /^Dark Midnight/ }).click();
  await expect(page.locator("body")).toHaveCSS("background-color", "rgb(18, 18, 18)");
  await page.getByRole("button", { name: "General", exact: true }).click();
  await expect(page.locator("body")).not.toHaveCSS("background-color", "rgb(18, 18, 18)");
});

test("the editor fits the desktop and storage failures leave the active theme alone", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 800 });
  await openDesktop(page, JSON.stringify({ version: 1, variables: { "--font-size-base": "14px" } }));
  const input = await editor(page);
  const region = page.locator("section").filter({ has: page.getByRole("textbox", { name: "Style JSON" }) });
  await input.fill(JSON.stringify({ version: 1, variables: { "--font-size-base": "16px" } }, null, 2));
  await region.scrollIntoViewIfNeeded();
  expect(await region.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await region.screenshot({ path: test.info().outputPath("style-editor.png") });
  await page.emulateMedia({ colorScheme: "dark" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await region.screenshot({ path: test.info().outputPath("style-editor-dark.png") });
  await page.evaluate(() => {
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key === "flock.desktop.styleOverrides.v1") throw new DOMException("quota");
      return write.call(this, key, value);
    };
  });
  await page.getByRole("button", { name: "Save styles", exact: true }).click();
  await expect(page.getByText(/Local storage is unavailable/)).toBeVisible();
  await expect(page.locator("body")).toHaveCSS("font-size", "14px");
});
