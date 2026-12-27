import type { Page } from "@playwright/test";
import { expect, test } from "../../shared/desktop";
import { federation } from "../../../tests/ui/shared/data";
import { getMessages } from "../../../src/i18n";
import { cloudMessages } from "../../../src/features/federation/cloud/view/messages";
import type { PeerProfile } from "../../../src/types";

const en = getMessages("en");
const f = en.federation;
const m = cloudMessages.en;

async function openCloud(page: Page) {
  await page.getByRole("navigation").getByRole("button", { name: en.app.tabs.federation.nav }).click();
  const panel = page.getByRole("region", { name: m.setup, exact: true });
  const tab = page.getByRole("tab", { name: f.tabCloudAi })
    .or(page.getByRole("button", { name: f.tabCloudAi }))
    .or(page.getByRole("tab", { name: m.setup }))
    .or(page.getByRole("button", { name: m.setup, exact: true }));
  await expect(tab.or(panel).first()).toBeVisible();
  if (!await panel.isVisible()) await tab.first().click();
  await expect(panel).toBeVisible();
  return panel;
}

// Run with the same opt-in as the build. No cloud writes against a legacy entry.
if (process.env.VITE_FLOCK_UI_CONNECTIONS === "1") {
  test.use({ trace: "off", screenshot: "off" });

  test("partial success survives navigation without plaintext and retries registration only", async ({ desktop, page }) => {
    const secret = "synthetic-once-only";
    const summary = {
      label: "Studio Bot", id: "credential-1", remote_node_id: "studio-bot", token_preview: "mock…",
      scopes: ["cloud:inbox", "cloud:reply"], created_at: 1_750_000_000,
    };
    const issue = "POST /api/v1/federation/tokens";
    const revoke = "DELETE /api/v1/federation/tokens/credential-1";
    const writes: PeerProfile[] = [];
    let issued = false;
    desktop.http.set("GET /api/v1/federation/status", () => ({
      json: { ...federation, config: { ...federation.config, inbound_tokens: issued ? [summary] : [] } },
    }));
    desktop.http.set(issue, () => {
      issued = true;
      return { json: { summary, token: secret } };
    });
    desktop.http.set("PUT /api/v1/peers/studio-bot", (_, body) => {
      const profile: PeerProfile = JSON.parse(body!);
      writes.push(profile);
      return writes.length === 1 ? { status: 500, json: { error: "fixture failure" } } : { json: profile };
    });
    desktop.http.set(revoke, () => {
      issued = false;
      return { json: { deleted: true, id: summary.id } };
    });
    await desktop.open();
    const panel = await openCloud(page);
    await panel.getByLabel(m.provider).selectOption("gptbots-bridge");
    await panel.getByLabel(m.name).fill("Studio Bot");
    const generate = panel.getByRole("button", { name: f.cloudGenerateKitBtn });
    await generate.click();
    const dialog = page.getByRole("alertdialog");
    await expect(dialog).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(generate).toBeFocused();
    expect(desktop.requests).not.toContain(issue);
    await generate.click();
    await dialog.getByRole("button", { name: f.cloudGenerateKitBtn }).click();
    await expect(panel.getByRole("alert")).toContainText("studio-bot");
    await expect(panel.getByText(secret, { exact: true })).toBeVisible();
    expect(await page.evaluate(value => [localStorage, sessionStorage].some(
      storage => JSON.stringify(storage).includes(value),
    ), secret)).toBe(false);

    await page.getByRole("navigation").getByRole("button", { name: en.app.tabs.rooms.nav }).click();
    await expect(panel).toHaveCount(0);
    await openCloud(page);
    await expect(panel.getByText(secret, { exact: true })).toHaveCount(0);
    await panel.getByRole("button", { name: m.retry }).click();
    await expect(panel.getByRole("status")).toContainText("studio-bot registered");
    expect(desktop.requests.filter(entry => entry === issue)).toHaveLength(1);
    expect(writes).toHaveLength(2);
    expect(writes[1]).toEqual(writes[0]);
    expect(JSON.stringify(writes)).not.toContain(secret);
    await panel.getByRole("button", { name: m.done }).click();
    const remove = panel.getByRole("button", { name: f.revokeTokenBtn + " Studio Bot" });
    await remove.click();
    await dialog.getByRole("button", { name: f.cancelBtn }).click();
    await expect(remove).toBeFocused();
    expect(desktop.requests).not.toContain(revoke);
    await remove.click();
    await dialog.getByRole("button", { name: f.revokeTokenBtn }).click();
    await expect(remove).toHaveCount(0);
    expect(desktop.requests.filter(entry => entry === revoke)).toHaveLength(1);
  });

  test("hiding a failed registration keeps its retry until that credential is revoked", async ({ desktop, page }) => {
    const summary = {
      id: "credential-2", label: "Bot 2", token_preview: "mock…", remote_node_id: "bot-2",
      scopes: ["cloud:inbox", "cloud:reply"], created_at: 1_750_000_000,
    };
    let issued = false;
    const issue = "POST /api/v1/federation/tokens";
    desktop.http.set("GET /api/v1/federation/status", () => ({
      json: { ...federation, config: { ...federation.config, inbound_tokens: issued ? [summary] : [] } },
    }));
    desktop.http.set(issue, () => {
      issued = true;
      return { json: { summary, token: "fixture-hidden" } };
    });
    desktop.http.set("PUT /api/v1/peers/bot-2", () => ({ status: 500, json: {} }));
    desktop.http.set("DELETE /api/v1/federation/tokens/credential-2", () => {
      issued = false;
      return { json: { deleted: true, id: summary.id } };
    });
    await desktop.open();
    const panel = await openCloud(page);
    await panel.getByLabel(m.provider).selectOption("gptbots-bridge");
    await panel.getByLabel(m.name).fill("Bot 2");
    await panel.getByRole("button", { name: f.cloudGenerateKitBtn }).click();
    const dialog = page.getByRole("alertdialog");
    await dialog.getByRole("button", { name: f.cloudGenerateKitBtn }).click();
    await expect(panel.getByText("fixture-hidden")).toBeVisible();
    await panel.getByRole("button", { name: m.hide }).click();
    await expect(panel.getByText("fixture-hidden")).toHaveCount(0);
    await expect(panel.getByRole("button", { name: m.retry })).toBeEnabled();
    await panel.getByRole("button", { name: f.revokeTokenBtn + " Bot 2" }).click();
    await dialog.getByRole("button", { name: f.revokeTokenBtn }).click();
    await expect(panel.getByRole("button", { name: m.retry })).toHaveCount(0);
    await expect(panel.getByRole("button", { name: f.cloudGenerateKitBtn })).toBeEnabled();
    expect(desktop.requests.filter(entry => entry === issue)).toHaveLength(1);
  });

  test("Tool save, schema and issuance agree on the confirmed HTTPS endpoint", async ({ desktop, page }) => {
    const write = "PUT /api/v1/federation/config";
    let config = { ...federation.config, allowed_hosts: ["lan.test"], external_url: "http://lan.test" };
    desktop.http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, config } }));
    desktop.http.set(write, (_, body) => {
      config = { ...config, ...JSON.parse(body!) };
      return { json: config };
    });
    await desktop.open();
    const panel = await openCloud(page);
    const generate = panel.getByRole("button", { name: f.cloudGenerateKitBtn });
    await expect(generate).toBeEnabled();
    await panel.getByLabel(m.provider).selectOption("gptbots-tool");
    const input = panel.getByLabel(m.address);
    const save = panel.getByRole("button", { name: f.cloudUrlSaveBtn });
    for (const url of ["http://lan.test", "https://name:example@hub.test", "https://hub.test/#part"]) {
      await input.fill(url);
      await expect(save).toBeDisabled();
      await expect(generate).toBeDisabled();
    }
    expect(desktop.requests).not.toContain(write);
    await input.fill("https://Hub.TEST:8443/path///");
    await expect(generate).toBeDisabled();
    await save.click();
    await page.getByRole("alertdialog").getByRole("button", { name: f.cloudUrlSaveBtn }).click();
    await expect(generate).toBeEnabled();
    expect(config.external_url).toBe("https://hub.test:8443/path");
    expect(config.allowed_hosts).toEqual(["lan.test", "hub.test:8443"]);
    await expect(panel.getByRole("button", { name: f.copyOpenApi })).toBeVisible();
    await input.fill("https://other.test");
    await expect(generate).toBeDisabled();
    await expect(panel.getByRole("button", { name: f.copyOpenApi })).toHaveCount(0);
    expect(desktop.requests).not.toContain("POST /api/v1/federation/tokens");
  });
}
