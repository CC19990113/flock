import { getMessages } from "../../src/i18n";
import type { FederationPairRequest, PeerStatusSummary, RemoteHubSummary } from "../../src/types";
import { federation, peer, status } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";
import { visit } from "../shared/navigation";

const t = getMessages("en");
const enabled = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  (process.env.VITE_FLOCK_UI_CONNECTIONS ?? "1") === "1";

test("02c connections routes one pairing notification and preserves the Hub and member IDs", async ({
  desktop, page,
}) => {
  await page.setViewportSize({ width: 1180, height: 780 });
  const hub: RemoteHubSummary = {
    id: "hub-7", display_name: "Studio laptop", remote_node_id: "node-7", peer_prefix: "lab",
    url: "https://lab.test", fallback_urls: [], mode: "paired", online: true, enabled: true,
    has_token: false, token_preview: "", auto_sync_peers: true, remote_peers: [], created_at: 1, updated_at: 2,
  };
  const remote = (id: string): PeerStatusSummary => ({
    ...peer, id: "lab:" + id, display_name: "Remote " + id, harness_kind: "remote",
    endpoint: { kind: "remote", url: hub.url, remote_hub_id: hub.id, remote_peer_id: id },
  });
  const target = remote("second");
  const peers = [peer, remote("first"), target];
  const pending: FederationPairRequest[] = [];
  const statusPath = "GET /api/v1/federation/status";
  desktop.http.set("GET /api/v1/status", () => ({ json: { ...status, peers } }));
  desktop.http.set(statusPath, () => ({ json: { ...federation, hubs: [hub], pending_pair_requests: pending } }));
  await desktop.open();
  await visit(page, "federation");
  await page.getByRole("tab", { name: t.federation.tabAdvanced }).click();
  await visit(page, "rooms");

  const reads = () => desktop.requests.filter(key => key === statusPath).length;
  const before = reads();
  const now = Date.now();
  const request: FederationPairRequest = {
    request_id: "pending-2", from_name: "Remote workstation", from_os: "test", from_node_id: "node-2",
    from_url: "https://remote.test", from_ip: "127.0.0.1", verification_code: "000000",
    status: "pending", created_at: now, expires_at: now + 60_000,
  };
  // One actionable request even when the status snapshot repeats it and includes an expired row.
  pending.push(request, request, { ...request, request_id: "older", created_at: now - 5000, expires_at: now - 1 });
  desktop.send({ type: "federation_pair_requested", payload: request });
  const toast = page.locator("[data-sonner-toast]").filter({ hasText: request.from_name });
  await expect(toast).toHaveCount(1);
  await expect.poll(reads).toBe(before + 1);
  await expect(page.getByRole("button", { name: t.app.tabs.federation.nav + " · 1", exact: true })).toBeVisible();
  await toast.getByRole("button", { name: t.federation.viewFederationBtn }).click();
  await expect(page.locator('[data-pair-key="incoming:pending-2"]')).toHaveCount(1);
  await expect(page.locator('[data-federation="connections"]')).toHaveCount(enabled ? 1 : 0);
  await expect(page.locator(".fed-subtabs")).toHaveCount(enabled ? 0 : 1);

  const drawer = page.getByRole("dialog", { name: hub.display_name });
  if (enabled) {
    await page.getByRole("button", { name: new RegExp(hub.display_name) }).press("Enter");
    await expect(drawer).toBeVisible();
  }
  const inspector = enabled ? drawer : page.getByRole("main");
  const member = inspector.getByText(target.display_name + " · @" + target.id, { exact: true });
  await member.locator("..").getByRole("button").press("Enter");
  await expect(page.getByRole("tab", { name: t.roster.tabRemote })).toHaveAttribute("aria-selected", "true");
  await expect(page.locator(".roster-split-view")).toHaveCount(enabled ? 0 : 1);
  if (enabled) {
    await expect(page.locator('[role="listitem"][data-active="true"]')).toContainText(target.display_name);
    await expect(page.locator("#roster-peer-id")).toHaveValue(target.id);
    await page.getByRole("button", { name: hub.id, exact: true }).press("Enter");
    await expect(drawer).toContainText(hub.remote_node_id!);
    await page.keyboard.press("Escape");
    await expect(drawer).toBeHidden();
  } else {
    await expect(page.locator(".roster-split-view .list-row.active")).toContainText(target.display_name);
  }
  expect(desktop.socketOpens).toBe(1);
  expect(desktop.requests.filter(key => /^(POST|PATCH|PUT|DELETE) .*\/(federation|peers)\//.test(key))).toEqual([]);
});
