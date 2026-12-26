import type { Page } from "@playwright/test";
import { getMessages } from "../../src/i18n";
import type { PeerProfile, PeerStatusSummary, RemoteHubSummary } from "../../src/types";
import { federation, peer, status } from "../../tests/ui/shared/data";
import { expect, test, type Desktop } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";

const enabled = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  process.env.VITE_FLOCK_UI_CONNECTIONS === "1";
const r = getMessages("en").roster;
const hub: RemoteHubSummary = {
  id: "hub-west", display_name: "West studio", remote_node_id: "west-node", peer_prefix: "west",
  url: "https://west.test", fallback_urls: [], mode: "paired", online: true, enabled: true,
  has_token: false, token_preview: "", auto_sync_peers: true, remote_peers: [], created_at: 1, updated_at: 2,
};

function remote(id: string): PeerStatusSummary {
  return {
    ...peer, id: "west:" + id, display_name: "远端 " + id, harness_kind: "remote",
    permissions: { ...peer.permissions, debounce_ms: 250 },
    endpoint: { kind: "remote", url: hub.url, remote_hub_id: hub.id, remote_peer_id: id },
  };
}
const first = remote("alpha");
const target = remote("beta");
const draft = "New name · 暂未保存";
const hubButton = (page: Page) => page.getByRole("button", { name: hub.id, exact: true });
const drawer = (page: Page) => page.getByRole("dialog", { name: hub.display_name });
const guard = (page: Page) => page.getByRole("dialog", { name: "Unsaved peer changes" });
const nameField = (page: Page) => page.getByPlaceholder(r.displayNamePlaceholder, { exact: true });
const idField = (page: Page) => page.getByPlaceholder(r.peerIdPlaceholder, { exact: true });
const editId = (page: Page) => enabled ? page.locator("#roster-peer-id") : idField(page);
const selected = (page: Page) => page.locator(enabled
  ? '[role="listitem"][data-active="true"]' : ".roster-split-view .list-row.active");

function installPeers(desktop: Desktop) {
  let current = target;
  const writes: PeerProfile[] = [];
  let active = 0;
  let peak = 0;
  const replies: Array<(status: number) => void> = [];
  desktop.http.set("GET /api/v1/status", () => ({ json: { ...status, peers: [peer, first, current] } }));
  desktop.http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, hubs: [hub] } }));
  desktop.http.set("PUT /api/v1/peers/" + encodeURIComponent(target.id), async (_, body) => {
    const payload: PeerProfile = JSON.parse(body!);
    writes.push(payload);
    peak = Math.max(peak, ++active);
    const code = await new Promise<number>(resolve => replies.push(resolve));
    active--;
    if (code !== 200) return { status: code, json: { error: "Synthetic write rejected" } };
    current = { ...current, ...payload };
    return { json: payload };
  });
  return {
    writes,
    peak: () => peak,
    reply: (code: number) => replies.shift()!(code),
    refresh: () => {
      current = { ...current, description: "Updated on server", display_name: "Server name" };
      desktop.send({ type: "peer_updated", payload: current });
    },
  };
}

async function openTarget(desktop: Desktop, narrow = false) {
  const page = desktop.page;
  const io = installPeers(desktop);
  await page.setViewportSize(narrow ? { width: 780, height: 620 } : { width: 1180, height: 780 });
  await desktop.open();
  await visit(page, "federation");
  if (enabled) {
    await page.getByRole("button", { name: new RegExp(hub.display_name) }).press("Enter");
    await expect(drawer(page)).toBeVisible();
  }
  const panel = enabled ? drawer(page) : page.getByRole("main");
  const member = panel.getByText(target.display_name + " · @" + target.id, { exact: true });
  await member.locator("..").getByRole("button").press("Enter");
  await expect(editId(page)).toHaveValue(target.id);
  await expect(nameField(page)).toHaveValue(target.display_name);
  if (!narrow) {
    await expect(page.getByRole("tab", { name: r.tabRemote })).toHaveAttribute("aria-selected", "true");
    await expect(selected(page)).toContainText(target.display_name);
  }
  return io;
}

function controls(page: Page) {
  const permission = (key: string, title: string) => enabled
    ? page.getByRole("switch", { name: title, exact: true }) : page.locator("#roster-perm-" + key);
  return {
    call: permission("can_be_called", r.canBeCalledTitle),
    initiate: permission("can_initiate", r.canInitiateTitle),
    submit: page.locator('main button[type="submit"]'),
    remove: page.getByRole("button", { name: r.deleteBtn, exact: true }),
    local: page.getByRole("tab", { name: r.tabLocal }),
  };
}

test("08c connections serializes two permissions, rolls back only the failed key and preserves a draft", async ({ desktop, page }) => {
  const io = await openTarget(desktop);
  const { call, initiate, submit, remove, local } = controls(page);
  await nameField(page).fill(draft);
  io.refresh();
  await expect(selected(page)).toContainText("Server name");
  await expect(nameField(page)).toHaveValue(draft);
  await call.press("Space");
  await expect.poll(() => io.writes.length).toBe(1);
  await expect(call).toBeDisabled();
  await expect(initiate).toBeEnabled();
  await initiate.press("Space");
  await expect(initiate).toHaveAttribute("aria-checked", "false");
  for (const control of [submit, remove, local]) await expect(control).toBeDisabled();
  if (enabled) await expect(hubButton(page)).toBeDisabled();
  await settle(page);
  expect(io.writes).toHaveLength(1);
  expect(io.writes[0]).toMatchObject({ id: target.id, display_name: "Server name",
    description: "Updated on server", permissions: { can_be_called: false, can_initiate: true } });
  io.reply(200);
  await expect.poll(() => io.writes.length).toBe(2);
  expect(io.writes[1]).toMatchObject({ id: target.id, display_name: "Server name",
    permissions: { can_be_called: false, can_initiate: false } });
  await expect(submit).toBeDisabled();
  io.reply(500);
  await expect(initiate).toHaveAttribute("aria-checked", "true");
  await expect(call).toHaveAttribute("aria-checked", "false");
  await expect(page.locator('main [role="alert"]').filter({ hasText: "Synthetic write rejected" })).toBeVisible();
  await expect(nameField(page)).toHaveValue(draft);
  await expect(submit).toBeEnabled();
  await expect(editId(page)).toHaveValue(target.id);
  expect(io.peak()).toBe(1);
  expect(io.writes).toHaveLength(2);
  expect(desktop.socketOpens).toBe(1);
});

test("08c connections blocks conflicting actions during an explicit save and restores focus on cancelled deletion", async ({ desktop, page }) => {
  const io = await openTarget(desktop);
  const { call, initiate, submit, remove, local } = controls(page);
  await nameField(page).fill(draft);
  await submit.press("Enter");
  await expect.poll(() => io.writes.length).toBe(1);
  expect(io.writes[0]).toMatchObject({ id: target.id, display_name: draft });
  for (const control of [call, initiate, submit, remove, local]) await expect(control).toBeDisabled();
  if (enabled) await expect(hubButton(page)).toBeDisabled();
  io.reply(200);
  await expect(remove).toBeEnabled();
  await expect(selected(page)).toContainText(draft);
  await remove.press("Enter");
  await expect(page.getByRole("alertdialog")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("alertdialog")).toBeHidden();
  await expect(remove).toBeFocused();
  expect(desktop.requests.filter(key => key.startsWith("DELETE "))).toEqual([]);
  expect(io.writes).toHaveLength(1);
});

if (enabled) {
  for (const action of ["Stay here", "Discard changes", "Save and continue", "Escape"] as const) {
    test("08c connections exits the network guard once via " + action, async ({ desktop, page }, info) => {
      const f = getMessages("en").federation;
      const writes: unknown[] = [];
      let config = { ...federation.config };
      desktop.http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, config } }));
      desktop.http.set("PUT /api/v1/federation/config", (_, body) => {
        const patch = JSON.parse(body!);
        writes.push(patch);
        config = { ...config, ...patch };
        return { json: config };
      });
      await desktop.open();
      await visit(page, "federation");
      const advanced = page.getByRole("tab", { name: f.tabAdvanced });
      const computers = page.getByRole("tab", { name: f.tabComputers });
      await advanced.click();
      const field = page.getByLabel(f.displayNameLabel, { exact: true });
      await field.fill("Draft");
      config = { ...config, display_name: "Remote snapshot", enabled: false };
      desktop.send({ type: "federation_updated" });
      await expect(page.getByText("Remote snapshot", { exact: true })).toBeVisible();
      await expect(field).toHaveValue("Draft");
      const focus: string[] = [];
      page.on("console", event => {
        if (event.text().startsWith("qa-focus ")) focus.push(event.text().slice(9));
      });
      await page.evaluate(() => {
        document.addEventListener("focusin", event => {
          const el = event.target;
          if (el instanceof HTMLElement && el.tagName === "BUTTON") {
            console.debug("qa-focus " + (el.getAttribute("aria-label") ?? el.innerText));
          }
        }, true);
      });
      const dialog = page.getByRole("dialog", { name: "Unsaved local changes" });
      if (action === "Escape") {
        await advanced.focus();
        await page.keyboard.press("Home");
        await expect(dialog).toBeVisible();
        await page.keyboard.press("Escape");
      } else {
        await computers.click();
        await dialog.getByRole("button", { name: action, exact: true }).click();
      }
      try {
        await settle(page);
        await expect(dialog).toHaveCount(0);
        if (action === "Stay here" || action === "Escape") {
          await expect(advanced).toBeFocused();
          await expect(field).toHaveValue("Draft");
          await expect(advanced).toHaveAttribute("aria-selected", "true");
        } else {
          await expect(computers).toHaveAttribute("aria-selected", "true");
        }
        expect(writes).toEqual(action === "Save and continue" ? [{ display_name: "Draft" }] : []);
      } finally {
        await info.attach("guard-focus", { body: JSON.stringify({ focus, writes }), contentType: "application/json" });
      }
    });
  }

  test("08c connections returns to a non-first member in a single pane and guards unsaved tags on Hub navigation", async ({ desktop, page }) => {
    const io = await openTarget(desktop, true);
    await expect(page.locator(".ui-panes")).toHaveAttribute("data-columns", "1");
    await page.locator(".ui-split-nav button").press("Enter");
    await expect(page.getByRole("tab", { name: r.tabRemote })).toHaveAttribute("aria-selected", "true");
    await expect(selected(page)).toContainText(target.display_name);
    await selected(page).press("Enter");
    await expect(editId(page)).toHaveValue(target.id);
    const alias = page.getByPlaceholder(r.aliasPlaceholder, { exact: true });
    await alias.fill("temporary");
    await hubButton(page).press("Enter");
    await guard(page).getByRole("button", { name: "Stay here" }).press("Enter");
    await expect(hubButton(page)).toBeFocused();
    await expect(alias).toHaveValue("temporary");
    await alias.fill("");
    await page.getByPlaceholder(r.capabilityPlaceholder, { exact: true }).fill("review");
    await hubButton(page).press("Enter");
    await expect(guard(page)).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(hubButton(page)).toBeFocused();
    await hubButton(page).press("Enter");
    await guard(page).getByRole("button", { name: "Discard and continue" }).press("Enter");
    await expect(drawer(page)).toContainText(hub.remote_node_id!);
    expect(io.writes).toHaveLength(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  });

  test("08c connections keeps the failed Hub save and its tags, then navigates only after one successful retry", async ({ desktop, page }) => {
    const io = await openTarget(desktop);
    await nameField(page).fill(draft);
    await page.getByPlaceholder(r.aliasPlaceholder, { exact: true }).fill("beta-alias");
    await page.getByPlaceholder(r.capabilityPlaceholder, { exact: true }).fill("review");
    await hubButton(page).press("Enter");
    const dialog = guard(page);
    const save = dialog.getByRole("button", { name: "Save and continue" });
    await save.press("Enter");
    await expect.poll(() => io.writes.length).toBe(1);
    await expect(dialog).toHaveAttribute("aria-busy", "true");
    await page.keyboard.press("Escape");
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Discard and continue" })).toBeDisabled();
    await expect(save).toBeDisabled();
    expect(io.writes[0]).toMatchObject({ id: target.id, display_name: draft, aliases: ["beta-alias"], capabilities: ["review"] });
    io.reply(500);
    await expect(save).toBeEnabled();
    await expect(page.locator("#roster-display-name")).toHaveValue(draft);
    await expect(page.locator('main [role="alert"]').filter({ hasText: "Synthetic write rejected" })).toBeVisible();
    await expect(drawer(page)).toHaveCount(0);
    await save.press("Enter");
    await expect.poll(() => io.writes.length).toBe(2);
    expect(io.writes[1]).toEqual(io.writes[0]);
    await expect(drawer(page)).toHaveCount(0);
    io.reply(200);
    await expect(drawer(page)).toContainText(hub.remote_node_id!);
    await expect(drawer(page)).toContainText(draft + " · @" + target.id);
    expect(io.peak()).toBe(1);
    expect(io.writes).toHaveLength(2);
  });
}
