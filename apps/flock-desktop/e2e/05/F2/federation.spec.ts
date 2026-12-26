import { expect, test, type Desktop } from "../../shared/desktop";
import { getMessages } from "../../../src/i18n";
import { pairMessages } from "../../../src/features/federation/pair/view/messages";
import { federation } from "../../../tests/ui/shared/data";
import { hub, incoming, longQueue } from "../../../tests/ui/05/F2/cases";

const statusPath = "GET /api/v1/federation/status";
const pairsPath = "GET /api/v1/federation/pair/requests";
const connections = process.env.VITE_FLOCK_UI_CONNECTIONS === "1";

async function open(desktop: Desktop, locale: "en" | "zh-CN" = "en") {
  const t = getMessages(locale);
  await desktop.open({ preferences: { locale } });
  await desktop.page.getByRole("navigation").getByRole("button", { name: t.app.tabs.federation.nav }).click();
  await expect(desktop.page.getByRole("tab", { name: t.federation.tabAdvanced })).toBeVisible();
}

for (const locale of ["en", "zh-CN"] as const) {
  test("both directions, long names, expiry, error and hub link · " + locale, async ({ desktop, page }) => {
    const m = pairMessages[locale];
    const name = (locale === "en" ? "LongRemoteComputer" : "远端电脑").repeat(20);
    const future = Date.now() + 120000;
    const requests = {
      incoming: longQueue.requests.incoming.map(r => ({ ...r, from_name: name, expires_at: future })),
      outgoing: longQueue.requests.outgoing.map(r => ({
        ...r, target_name: name, expires_at: r.request_id === "7" ? 1 : future,
        error: r.request_id === "7" ? "Synthetic relay failure" : null,
      })),
    };
    desktop.http.set(statusPath, () => ({ json: { ...federation, hubs: [hub], pending_pair_requests: requests.incoming } }));
    desktop.http.set(pairsPath, () => ({ json: requests }));
    await open(desktop, locale);
    const queue = page.getByRole("region", { name: m.queue });
    await expect(queue.getByRole("listitem")).toHaveCount(16);
    const last = queue.locator('[data-pair-key="outgoing:7"]');
    await last.scrollIntoViewIfNeeded();
    await expect(last).toContainText("Synthetic relay failure");
    await expect(last).toContainText(m.expired);
    await expect(last.getByRole("button")).toHaveCount(0);
    expect(await page.locator(".page-scroll").evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
    const link = queue.locator('[data-pair-key="incoming:7"]').getByRole("button", { name: m.linked });
    await link.click();
    await expect(page.getByRole("dialog")).toContainText(hub.remote_node_id!);
    await page.keyboard.press("Escape");
    await expect(link).toBeFocused();
  });
}

test("hub and inbound credential dialogs restore keyboard focus without saving", async ({ desktop, page }) => {
  const f = getMessages("en").federation;
  await open(desktop);
  await page.getByRole("tab", { name: f.tabAdvanced }).click();
  for (const name of [f.addManualHubBtn, f.createTokenBtn]) {
    const trigger = page.getByRole("button", { name, exact: true });
    await trigger.focus();
    await page.keyboard.press("Enter");
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();
    await dialog.getByRole("textbox").first().focus();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await expect(trigger).toBeFocused();
  }
  expect(desktop.requests.filter(key => /^POST .*federation\/(tokens|hubs)$/.test(key))).toEqual([]);
});

test("a bad read retains the last queue and disables stale decisions until retry", async ({ desktop, page }) => {
  const current = { ...incoming, expires_at: Date.now() + 120000 };
  let bad = false;
  desktop.http.set(pairsPath, () => ({ json: { incoming: bad ? null : [current], outgoing: [] } }));
  const f = getMessages("en").federation;
  await open(desktop);
  const queue = page.getByRole("region", { name: pairMessages.en.queue });
  const approve = queue.getByRole("button", { name: f.approveBtn });
  await expect(approve).toBeEnabled();
  bad = true;
  await page.getByRole("button", { name: f.refreshBtn, exact: true }).click();
  await expect(queue.getByRole("alert")).toBeVisible();
  await expect(approve).toBeDisabled();
  bad = false;
  await queue.getByRole("button", { name: "Retry" }).click();
  await expect(approve).toBeEnabled();
});

test("approval requires the same live request, cancels without writing and submits at most once", async ({ desktop, page }) => {
  const f = getMessages("en").federation;
  const m = pairMessages.en;
  const endpoint = "POST /api/v1/federation/pair/requests/shared/approve";
  let item = { ...incoming, expires_at: Date.now() + 120000 };
  desktop.http.set(pairsPath, () => ({ json: { incoming: [item], outgoing: [] } }));
  desktop.http.set(endpoint, () => {
    item = { ...item, status: "approved" };
    return { json: item };
  });
  await open(desktop);
  const queue = page.getByRole("region", { name: m.queue });
  const approve = queue.getByRole("button", { name: f.approveBtn });
  await approve.click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toContainText(item.verification_code);
  await page.keyboard.press("Escape");
  await expect(approve).toBeFocused();
  await approve.click();
  item = { ...item, verification_code: "999000" };
  desktop.send({ type: "federation_updated" });
  // Radix hides the background from the accessibility tree while confirming.
  await expect(page.locator('[data-pair-key="incoming:shared"]')).toContainText("999000");
  const confirm = dialog.getByRole("button", { name: f.approveBtn });
  await confirm.click();
  await expect(dialog.getByRole("alert")).toContainText(m.changed);
  await page.keyboard.press("Escape");
  expect(desktop.requests).not.toContain(endpoint);
  await approve.click();
  await expect(dialog).toContainText("999000");
  await confirm.evaluate(button => {
    (button as HTMLButtonElement).click();
    (button as HTMLButtonElement).click();
  });
  await expect(queue).toContainText(m.approved);
  expect(desktop.requests.filter(key => key === endpoint)).toHaveLength(1);
});

if (connections) {
  async function openDraft(desktop: Desktop) {
    const { page } = desktop;
    const f = getMessages("en").federation;
    const m = pairMessages.en;
    let config = { ...federation.config };
    const writes: unknown[] = [];
    desktop.http.set(statusPath, () => ({ json: { ...federation, config } }));
    desktop.http.set("PUT /api/v1/federation/config", (_, body) => {
      const patch = JSON.parse(body!);
      writes.push(patch);
      config = { ...config, ...patch };
      return { json: config };
    });
    await open(desktop);
    const advanced = page.getByRole("tab", { name: f.tabAdvanced });
    const computers = page.getByRole("tab", { name: f.tabComputers });
    await advanced.click();
    const name = page.getByLabel(f.displayNameLabel, { exact: true });
    await name.fill("Draft");
    config = { ...config, display_name: "Changed remotely", enabled: false };
    desktop.send({ type: "federation_updated" });
    await expect(page.getByText("Changed remotely", { exact: true })).toBeVisible();
    await expect(name).toHaveValue("Draft");
    const dialog = page.getByRole("dialog");
    async function expectStayed() {
      await expect(advanced).toBeFocused();
      await expect(dialog).toHaveCount(0);
      await expect(advanced).toHaveAttribute("aria-selected", "true");
      await expect(computers).toBeEnabled();
      await expect(name).toHaveValue("Draft");
      expect(writes).toEqual([]);
    }
    return { f, m, advanced, computers, name, dialog, writes, expectStayed };
  }

  test("background refresh preserves edited fields and dirty navigation can stay, save or discard", async ({ desktop }) => {
    const { m, advanced, computers, name, dialog, writes, expectStayed } = await openDraft(desktop);
    await computers.click();
    await dialog.getByRole("button", { name: m.stay }).click();
    await expectStayed();
    await computers.click();
    await dialog.getByRole("button", { name: m.discard }).click();
    await expect(computers).toHaveAttribute("aria-selected", "true");
    expect(writes).toEqual([]);
    await advanced.click();
    await expect(name).toHaveValue("Changed remotely");
    await name.fill("Saved");
    await computers.click();
    await dialog.getByRole("button", { name: m.save }).click();
    await expect(computers).toHaveAttribute("aria-selected", "true");
    expect(writes).toEqual([{ display_name: "Saved" }]);
  });

  test("background refresh preserves edited fields through Home, Escape and direct save cancellation", async ({ desktop, page }) => {
    const { f, m, advanced, computers, name, dialog, writes, expectStayed } = await openDraft(desktop);
    await advanced.focus();
    await page.keyboard.press("Home");
    await expect(dialog).toHaveAccessibleName(m.dirty);
    await page.keyboard.press("Escape");
    await expectStayed();

    const directSave = page.getByRole("button", { name: f.saveConfigBtn, exact: true });
    await directSave.press("Enter");
    await expect(dialog.getByRole("button", { name: f.saveConfigBtn, exact: true })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(directSave).toBeFocused();
    await expect(name).toHaveValue("Draft");
    expect(writes).toEqual([]);

    await advanced.press("Home");
    await dialog.getByRole("button", { name: m.save }).press("Enter");
    await expect(computers).toHaveAttribute("aria-selected", "true");
    expect(writes).toEqual([{ display_name: "Draft" }]);
  });
}
