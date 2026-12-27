import type { Page } from "@playwright/test";
import { onboardingMessages } from "../../src/features/onboarding/messages";
import { getMessages } from "../../src/i18n";
import { goal, peer, status } from "../../tests/ui/shared/data";
import { group as mcp } from "../../tests/ui/07/M1/cases";
import { group as skill } from "../../tests/ui/07/K1/cases";
import { expect, test } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";
import { operations } from "./operations";

const t = getMessages("en");
const settings = t.settings;
const button = (page: Page, name: string) => page.getByRole("button", { name, exact: true });

test("08c operations selects each page and its overlay exclusively", async ({ desktop, page }, info) => {
  await desktop.open();
  const main = page.getByRole("main");
  await visit(page, "goals");
  await expect(main).toContainText(goal.goal.title);
  await expect(main.locator(".card").first()).toBeVisible();
  const observed: Record<string, string> = {};
  for (const [tab, modern, legacy] of [
    ["harnesses", '[data-catalog="harness"]', ".harness-toolbar-actions"],
    ["mcp", '[data-catalog="mcp"]', ".harness-toolbar-actions"],
    ["skills", '[data-catalog="skill"]', ".harness-toolbar-actions"],
    ["logs", '[role="listbox"]', ".logs-row"],
    ["settings", "#settings-update-title", ".settings-container"],
  ] as const) {
    await visit(page, tab);
    await expect(main).toHaveCount(1);
    await expect(main.locator(modern)).toHaveCount(operations ? 1 : 0);
    await expect(main.locator(legacy)).toHaveCount(operations ? 0 : tab === "logs" ? 12 : 1);
    observed[tab] = operations ? modern : legacy;
  }
  await expect(page.getByRole("dialog")).toHaveCount(0);
  const replay = button(page, settings.replayOnboarding);
  await replay.press("Enter");
  const guide = page.getByRole("dialog");
  await expect(guide).toHaveCount(1);
  await expect(guide.getByRole("tab")).toHaveCount(5);
  await expect(guide.locator(".onboarding-stepper")).toHaveCount(operations ? 0 : 1);
  await expect(guide.locator(".onboarding-hero")).toHaveCount(operations ? 0 : 1);
  await expect(guide.getByRole("heading", { name: onboardingMessages.en.steps[0].title })).toHaveCount(operations ? 1 : 0);
  await guide.getByRole("button", { name: t.onboarding.skipBtn }).press("Enter");
  await expect(guide).toHaveCount(0);
  await visit(page, "rooms");
  await expect(page.locator("[data-catalog], #settings-update-title, .settings-container, .onboarding-stepper")).toHaveCount(0);
  expect([desktop.socketOpens, desktop.sockets.size, desktop.peakSockets]).toEqual([1, 1, 1]);
  await info.attach("routes", { body: JSON.stringify({ observed, overlay: operations ? "Onboarding" : "OnboardingWizard",
    sockets: desktop.socketOpens }), contentType: "application/json" });
});

test("08c operations never offers auto-approval for an ambiguous peer", async ({ desktop, page }) => {
  const peers = [peer, { ...peer, id: "other" }];
  desktop.http.set("GET /api/v1/status", () => ({ json: { ...status, peers_online: 2, peers } }));
  desktop.http.set("GET /api/v1/peers", () => ({ json: peers }));
  desktop.http.set("GET /api/v1/peers/other/sessions", () => ({ json: [] }));
  await desktop.open();
  await visit(page, "harnesses");
  await expect.poll(() => desktop.requests.includes("GET /api/v1/peers/other/sessions")).toBe(true);
  if (operations) await page.locator('[data-asset-key="harness:chatgpt"]').press("Enter");
  await expect(page.getByRole("main")).toContainText("ChatGPT");
  await expect(page.getByRole("switch", { name: t.harnesses.skipPermissionsLabel })).toHaveCount(0);
  expect(desktop.requests.filter(r => /^(POST|PUT|DELETE) .*peers/.test(r))).toEqual([]);
});

for (const tab of ["mcp", "skills"] as const) {
  test("08c operations rejects ambiguous " + tab + " sources without writing", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 1180, height: 780 });
    const group = tab === "mcp" ? mcp : skill;
    const instance = group.instances[0];
    const duplicate = { ...instance, [tab === "mcp" ? "config_path" : "path"]: "/mock/duplicate" };
    desktop.http.set("GET /api/v1/" + tab + "/overview", () => ({
      json: { managed: [], discovered: [{ ...group, instances: [instance, duplicate] }] },
    }));
    await desktop.open();
    await visit(page, tab);
    const main = page.getByRole("main");
    if (operations) await main.locator(tab === "mcp" ? '[data-asset-key="mcp:discovered:atlas"]'
      : '[data-asset-key="skill:discovered:beta"]').press("Enter");
    const trigger = main.getByRole("button", { name: "Adopt & Take Over", exact: true });
    await trigger.press("Enter");
    const dialog = page.getByRole("dialog");
    await expect(dialog).toHaveCount(1);
    await expect(dialog.locator('input[type="radio"][value="claude"]:disabled')).toHaveCount(2);
    await expect(dialog.getByRole("button", { name: "Preview Dry-Run Diff" })).toBeDisabled();
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(trigger).toBeFocused();
    expect(desktop.requests.filter(r => /^(POST|PUT|DELETE) .*\/(skills|mcp)/.test(r))).toEqual([]);
  });

  test("08c operations blocks locked " + tab + " takeover", async ({ desktop, page }) => {
    await page.setViewportSize({ width: 1180, height: 780 });
    const group = tab === "mcp" ? mcp : skill;
    desktop.http.set("GET /api/v1/" + tab + "/overview", () => ({
      json: { managed: [], discovered: [{ ...group, locked: true }] },
    }));
    await desktop.open();
    await visit(page, tab);
    const main = page.getByRole("main");
    if (operations) await main.locator(tab === "mcp" ? '[data-asset-key="mcp:discovered:atlas"]'
      : '[data-asset-key="skill:discovered:beta"]').press("Enter");
    await expect(main).toContainText(group.id);
    const adopt = main.getByRole("button", { name: "Adopt & Take Over", exact: true });
    await expect(adopt).toBeDisabled();
    expect(desktop.requests.filter(r => /^(POST|PUT|DELETE) .*\/(skills|mcp)/.test(r))).toEqual([]);
  });
}

test.describe("08c operations new entry", () => {
  test.skip(!operations, "Requires the shell and operations pages");

  test("settings retains both IPC and HTTP diagnostics after remount, no install", async ({ desktop, page }) => {
    const ipc = "QA check failure 712";
    const power = "QA sleep failure 713";
    desktop.native.set("check_app_update", () => { throw new Error(ipc); });
    desktop.http.set("POST /api/v1/control/sleep", () => ({ status: 500, json: { error: power } }));
    await desktop.open();
    await visit(page, "settings");
    const alerts = page.getByRole("main").getByRole("alert");
    const checks = () => desktop.commands.filter(c => c === "check_app_update").length;
    const previous = checks();
    await button(page, settings.update.checkBtn).press("Enter");
    await expect(alerts.filter({ hasText: ipc })).toHaveCount(1);
    expect(checks()).toBeGreaterThan(previous);
    await button(page, settings.powerSleepNow).press("Space");
    await expect(alerts.filter({ hasText: power })).toHaveCount(1);
    await visit(page, "rooms");
    await visit(page, "settings");
    await expect(alerts.filter({ hasText: ipc })).toHaveCount(1);
    await expect(alerts.filter({ hasText: power })).toHaveCount(1);
    await expect(button(page, settings.powerSleepNow)).toBeEnabled();
    await expect(page.getByText(settings.update.upToDateBadge, { exact: true })).toHaveCount(0);
    expect(desktop.commands).not.toContain("download_and_install_update");
    expect(desktop.requests.filter(r => r === "POST /api/v1/control/sleep")).toHaveLength(1);
  });

  test("reset changes preferences only on confirm and restores focus", async ({ desktop, page }) => {
    await desktop.open({ preferences: { uiStyle: "ledger", theme: "dark" } });
    await visit(page, "settings");
    const reset = button(page, settings.resetDefaults);
    const prefs = () => page.evaluate(() => JSON.parse(localStorage.getItem("flock.desktop.preferences.v1")!));
    const before = await prefs();
    await reset.press("Enter");
    await expect(page.getByRole("alertdialog")).toHaveCount(1);
    await page.keyboard.press("Escape");
    await expect(reset).toBeFocused();
    expect(await prefs()).toEqual(before);
    await reset.press("Space");
    await button(page, "Reset settings").press("Enter");
    await expect(page.getByRole("alertdialog")).toHaveCount(0);
    await expect(reset).toBeFocused();
    await expect.poll(prefs).toMatchObject({ theme: "system", uiStyle: "graphite" });
  });

  test("previews match the actual canvas, text and accent of the represented choice", async ({ desktop, page }, info) => {
    await desktop.open();
    await visit(page, "settings");
    const html = page.locator("html");
    const samples = [];
    const read = (node: Element) => ["--bg-canvas", "--text-primary", "--accent-primary"]
      .map(key => getComputedStyle(node).getPropertyValue(key).trim());
    for (const mode of ["light", "dark"] as const) {
      const theme = page.getByRole("main").getByRole("button").filter({
        has: page.getByText(settings.themeNames[mode], { exact: true }),
      });
      const preview = await theme.locator("[data-layout]").evaluate(read);
      await theme.click();
      await expect(html).toHaveAttribute("data-theme", mode);
      samples.push({ choice: mode, preview, actual: await html.evaluate(read) });
      for (const style of ["graphite", "instrument", "ledger"] as const) {
        const option = page.getByRole("main").getByRole("button").filter({
          has: page.getByText(settings.uiStyles[style].name, { exact: true }),
        });
        const preview = await option.locator("[data-layout]").evaluate(read);
        await option.click();
        await expect(html).toHaveAttribute("data-ui-style", style);
        await expect(option).toHaveAttribute("aria-pressed", "true");
        samples.push({ choice: style + "-" + mode, preview, actual: await html.evaluate(read) });
      }
    }
    await info.attach("palettes", { body: JSON.stringify(samples), contentType: "application/json" });
    for (const sample of samples) {
      expect(sample.actual.every(Boolean)).toBe(true);
      expect.soft(sample.preview, sample.choice).toEqual(sample.actual);
    }
  });

  test("persists distinct dismissal, skip and completion with the old handled flag", async ({ desktop, page }, info) => {
    const read = () => page.evaluate(() => ({
      state: JSON.parse(localStorage.getItem("flock.desktop.onboardingState.v1") ?? "null"),
      old: localStorage.getItem("flock.desktop.onboardingCompleted.v1"),
    }));
    const states = [];
    await desktop.open({ onboarding: true, web: "locked" });
    await page.getByLabel(t.app.webUnlockTitle, { exact: true }).fill("fixture");
    await button(page, t.app.webUnlockBtn).click();
    const guide = page.getByRole("dialog");
    const tabs = guide.getByRole("tab");
    await tabs.nth(3).click();
    await page.keyboard.press("Escape");
    await expect(guide).toHaveCount(0);
    states.push(await read());
    expect(states.at(-1)).toEqual({ old: null, state: { status: "dismissed", step: 3 } });
    await page.reload();
    await expect(tabs.nth(3)).toHaveAttribute("aria-selected", "true");
    await button(page, t.onboarding.skipBtn).click();
    await expect(guide).toHaveCount(0);
    states.push(await read());
    expect(states.at(-1)).toEqual({ old: "1", state: { status: "skipped", step: 0 } });
    await page.reload();
    await expect(page.getByRole("main")).toBeVisible();
    await expect(guide).toHaveCount(0);
    expect(await read()).toEqual(states.at(-1));
    await visit(page, "settings");
    await button(page, settings.replayOnboarding).press("Enter");
    await expect(tabs.first()).toHaveAttribute("aria-selected", "true");
    await tabs.last().click();
    await button(page, t.onboarding.finishBtn).click();
    await expect(guide).toHaveCount(0);
    states.push(await read());
    expect(states.at(-1)).toEqual({ old: "1", state: { status: "complete", step: 0 } });
    await page.reload();
    await expect(page.getByRole("main")).toBeVisible();
    await expect(guide).toHaveCount(0);
    expect(await read()).toEqual(states.at(-1));
    await info.attach("states", { body: JSON.stringify(states), contentType: "application/json" });
  });

  test("old handled marker suppresses auto-open even with stale dismissed data", async ({ desktop, page }) => {
    await page.addInitScript(() => {
      localStorage.setItem("flock.desktop.onboardingCompleted.v1", "1");
      localStorage.setItem("flock.desktop.onboardingState.v1", JSON.stringify({ status: "dismissed", step: 4 }));
    });
    await desktop.open({ onboarding: true });
    await settle(page);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await visit(page, "settings");
    await button(page, settings.replayOnboarding).click();
    await expect(page.getByRole("dialog").getByRole("tab").first()).toHaveAttribute("aria-selected", "true");
    expect(desktop.socketOpens).toBe(1);
  });
});
