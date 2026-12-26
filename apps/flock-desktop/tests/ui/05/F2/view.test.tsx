import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { FederationView } from "../../../../src/components/FederationView";
import * as ui from "../../../../src/components/ui";
import { FederationPage, type FederationPageProps } from "../../../../src/features/federation";
import { Network } from "../../../../src/features/federation/pair/view/Network";
import { pairMessages } from "../../../../src/features/federation/pair/view/messages";
import { useFederation } from "../../../../src/features/federation/pair/view/useFederation";
import {
  checkInvites, checkPairs, checkStatus, linkedMembers, networkFields, networkPatch, resolveSection,
} from "../../../../src/features/federation/pair/view/state";
import { assertMessageParity, DesktopProvider, type Desktop } from "../../../../src/runtime";
import type { FederationInviteSummary, PeerStatusSummary } from "../../../../src/types";
import { federation, peer } from "../../shared/data";
import { both, hub, incoming, longQueue } from "./cases";

const fixture = {
  ...federation, hubs: [hub],
  pending_pair_requests: longQueue.requests.incoming.map(row => ({ ...row, expires_at: 1 })),
};

function render(Page: typeof FederationPage | typeof FederationView, props: FederationPageProps) {
  const desktop: Desktop = {
    scopeId: 0, route: { tab: "federation" }, navigate: vi.fn(), subscribeWs: vi.fn(),
    online: props.online, paused: false, sleeping: false,
  };
  return renderToStaticMarkup(<PreferencesProvider>
    <DesktopProvider value={desktop}><Page {...props} /></DesktopProvider>
  </PreferencesProvider>);
}

it("exports a separate connections page and retains the classic entry without mount-time writes", () => {
  assertMessageParity(pairMessages["zh-CN"], pairMessages.en);
  const props = { online: false, status: fixture, onRefresh: vi.fn(), onSavePeer: vi.fn() };
  const current = render(FederationPage, props);
  const classic = render(FederationView, props);
  expect(current).toContain('data-federation="connections"');
  expect(classic).toContain("fed-subtabs");
  expect(classic).not.toContain('data-federation="connections"');
  for (const html of [current, classic]) {
    expect(html.match(/data-pair-key="incoming:/g)).toHaveLength(8);
    expect(html).not.toContain(incoming.verification_code);
    expect(html).not.toContain("modal-backdrop");
  }
  expect(props.onRefresh).not.toHaveBeenCalled();
  expect(props.onSavePeer).not.toHaveBeenCalled();
});

it("shows an error for a malformed first snapshot instead of a fabricated empty directory", () => {
  const html = render(FederationPage, {
    online: true, status: { ...fixture, hubs: [{ ...hub, remote_peers: null! }] }, onRefresh: vi.fn(),
  });
  expect(html).toContain('role="alert"');
  expect(html).not.toContain('data-federation="connections"');
});

it("rejects malformed lists before replacing a good snapshot, including invalid deadlines", () => {
  expect(checkPairs(both, "bad")).toBe(both);
  expect(checkStatus(fixture, "bad")).toBe(fixture);
  expect(checkInvites([], "bad")).toEqual([]);
  expect(() => checkPairs({ ...both, incoming: null! }, "bad")).toThrow("bad");
  expect(() => checkPairs({ ...both, incoming: [{ ...incoming, expires_at: NaN }] }, "bad")).toThrow("bad");
  expect(() => checkInvites([{} as FederationInviteSummary], "bad")).toThrow("bad");
  expect(() => checkStatus({ ...fixture, pending_pair_requests: null! }, "bad")).toThrow("bad");
});

it("selects hub members by endpoint.remote_hub_id, preserving their actual local peer IDs", () => {
  const peers: PeerStatusSummary[] = [
    peer,
    { ...peer, id: "local-42", endpoint: { kind: "remote", remote_hub_id: hub.id, url: hub.url } },
    { ...peer, id: "studio:observer", endpoint: { kind: "remote", remote_hub_id: "other", url: hub.url } },
  ];
  expect(linkedMembers(peers, hub.id).map(p => p.id)).toEqual(["local-42"]);
  expect(linkedMembers(peers, "missing")).toEqual([]);
});

it("routes hub links to computers and accepts both workspace section names", () => {
  expect(resolveSection("cloud", hub.id)).toBe("computers");
  expect(resolveSection("cloud")).toBe("cloud");
  expect(resolveSection("advanced")).toBe("advanced");
  expect(resolveSection("storage")).toBe("workspace");
  expect(resolveSection("workspace")).toBe("workspace");
  expect(resolveSection("unknown")).toBe("computers");
});

it("keeps local changes on refresh and writes only edited network fields", () => {
  const changes = { display_name: " Local ", allowed_hosts: " a.example, , b.example " };
  const refreshed = { ...fixture.config, display_name: "Background", enabled: false, projection_max_bytes: 123 };
  expect({ ...networkFields(refreshed), ...changes }).toMatchObject({ display_name: " Local ", enabled: false });
  expect(networkPatch(changes)).toEqual({ display_name: "Local", allowed_hosts: ["a.example", "b.example"] });
  expect(networkPatch({ external_url: " ", iroh_custom_relay_url: "" })).toEqual({
    external_url: null, iroh_custom_relay_url: null,
  });
  expect(networkPatch({})).toEqual({});
});

it("keeps the selected tab available to Dialog on the closing render after cancelling navigation", () => {
  const dialog = vi.spyOn(ui, "Dialog");
  const props = { online: false, status: fixture, onRefresh: vi.fn() };
  // Model the ref already populated at open. Radix returns focus after leaving is cleared.
  const advanced = { focus: vi.fn() } as unknown as HTMLElement;
  const activeTab = { current: advanced };
  const setLeaving = vi.fn();
  let leaving: "computers" | null = "computers";
  function Draft() {
    const c = useFederation(props);
    return <Network c={{ ...c, dirty: true, changes: { display_name: "Draft" }, activeTab, leaving, setLeaving }} />;
  }
  render(Draft, props);
  const opened = dialog.mock.lastCall![0];
  expect(opened.open).toBe(true);
  expect(opened.returnFocusRef?.current).toBe(advanced);
  opened.onOpenChange(false);
  expect(setLeaving).toHaveBeenCalledWith(null);
  leaving = null;
  render(Draft, props);
  const closed = dialog.mock.lastCall![0];
  expect(closed.open).toBe(false);
  expect(closed.returnFocusRef?.current).toBe(advanced);
});
