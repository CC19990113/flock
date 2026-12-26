import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";
import type { RouteTarget } from "../../../src/contracts/desktop";
import type { PeerStatusSummary } from "../../../src/types";
import { federation, peer } from "../shared/data";

const remote: PeerStatusSummary = {
  ...peer, id: "lab:second", display_name: "Second remote member", harness_kind: "remote",
  endpoint: { kind: "remote", url: "https://lab.test", remote_hub_id: "hub-7", remote_peer_id: "second" },
};
const peers = [peer, { ...remote, id: "lab:first", display_name: "First remote member" }, remote];

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
});

it.each([
  { shell: undefined, connections: undefined, enabled: true },
  { shell: undefined, connections: "1", enabled: true },
  { shell: "1", connections: "1", enabled: true },
  { shell: undefined, connections: "0", enabled: false },
  { shell: "0", connections: "1", enabled: false },
  { shell: "invalid", connections: "1", enabled: false },
  { shell: undefined, connections: "invalid", enabled: false },
])("mounts one roster and federation entry for SHELL=$shell CONNECTIONS=$connections", async ({
  shell, connections, enabled,
}) => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shell);
  vi.stubEnv("VITE_FLOCK_UI_CONNECTIONS", connections);
  vi.stubGlobal("navigator", { language: "en-US" });
  const { features } = await import("../../../src/app/features");
  const { PreferencesProvider } = await import("../../../src/PreferencesContext");
  const { getScopeId } = await import("../../../src/runtime/scope");
  const { useDesktopController } = await import("../../../src/app/controller");
  const { AppShell } = await import("../../../src/app/AppShell");
  const roster = vi.spyOn(await import("../../../src/features/roster"), "RosterPage");
  const fed = vi.spyOn(await import("../../../src/features/federation"), "FederationPage");
  const navigate = vi.fn();

  function Screen({ target }: { target: RouteTarget }) {
    const model = useDesktopController(getScopeId());
    if (model.activeTab !== target.tab) {
      model.navigate(target);
      return null;
    }
    const desktop = { ...model.desktop, online: true, navigate };
    return <AppShell workspace={features.shell} model={{
      ...model, desktop, navigate, online: true, peers, visiblePeers: peers, federationStatus: federation,
    }} />;
  }
  const render = (target: RouteTarget) => renderToStaticMarkup(
    <PreferencesProvider><Screen target={target} /></PreferencesProvider>
  );

  expect(features.connections).toBe(connections === undefined ? true : connections === "1");
  const directory = render({ tab: "roster", peerId: remote.id });
  expect(directory.includes("roster-split-view")).toBe(!enabled);
  expect(directory.includes('class="ui-split"')).toBe(enabled);
  expect(roster).toHaveBeenCalledTimes(enabled ? 1 : 0);
  expect(directory).toMatch(/<input\b[^>]*value="lab:second"/);
  if (enabled) {
    const props = roster.mock.calls[0][0];
    expect(props.peerId).toBe(remote.id);
    props.onOpenHub?.("hub-7");
    expect(navigate.mock.calls).toEqual([[{ tab: "federation", hubId: "hub-7" }]]);
  }

  const hubs = render({ tab: "federation", hubId: "hub-7" });
  expect(hubs.includes('class="fed-subtabs"')).toBe(!enabled);
  expect(hubs.includes('data-federation="connections"')).toBe(enabled);
  expect(fed).toHaveBeenCalledTimes(enabled ? 1 : 0);
  if (enabled) {
    expect(fed.mock.calls[0][0]).toMatchObject({
      online: true, peers, status: federation, onSavePeer: expect.any(Function), onRefresh: expect.any(Function),
    });
  }
}, 15_000); // The first case loads the entire desktop module graph on a cold worker.
