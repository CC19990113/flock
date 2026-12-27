import { afterEach, expect, it, vi } from "vitest";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
});

it("R07 resolves the default Global Memory page and the shared-query fallback through routes", { timeout: 30000 }, async () => {
  const model = {
    online: true, sgSyncing: false, federationStatus: { hubs: [] },
    rooms: [], peers: [], navigate: vi.fn(), handleOpenWizard: vi.fn(),
  };
  for (const enabled of [true, false]) {
    vi.resetModules();
    vi.stubEnv("VITE_FLOCK_UI_SHELL", undefined);
    vi.stubEnv("VITE_FLOCK_UI_SESSIONGRAPH", enabled ? undefined : "0");
    const { routes } = await import("../../../../src/app/routes");
    const { SessionGraphPage, SharedSessionGraphPage } = await import("../../../../src/features/sessiongraph");
    const { SessionGraphView } = await import("../../../../src/components/SessionGraphView");
    const runtime = await import("../../../../src/runtime");
    vi.spyOn(runtime, "useDesktop").mockReturnValue({ scopeId: 1 });
    const page = routes.sessiongraph.Page({ model });
    expect(page.type).toBe(enabled ? SessionGraphPage : SharedSessionGraphPage);
    const child = page.type(page.props);
    if (enabled) {
      expect(child.type).toBe(SessionGraphView);
      expect(child.props.rooms).toBe(model.rooms);
      expect(child.props.peers).toBe(model.peers);
      child.props.onNavigateToRoom("destination");
      expect(model.navigate).toHaveBeenCalledWith({ tab: "rooms", roomId: "destination" });
    } else {
      expect(child.type.name).toBe("QueryPage");
      expect(child.props.onOpenWizard).toBe(model.handleOpenWizard);
    }
  }
});

it("R20 mounts both the default memory page and shared query fallback through ViewHost", { timeout: 30000 }, async () => {
  for (const enabled of [undefined, "0"]) {
    vi.resetModules();
    vi.stubEnv("VITE_FLOCK_UI_SHELL", undefined);
    vi.stubEnv("VITE_FLOCK_UI_SESSIONGRAPH", enabled);
    const { createElement: h } = await import("react");
    const { renderToStaticMarkup } = await import("react-dom/server");
    const { PreferencesProvider } = await import("../../../../src/PreferencesContext");
    const { UiTooltipProvider } = await import("../../../../src/components/ui");
    const { DesktopProvider } = await import("../../../../src/runtime");
    const { ViewHost } = await import("../../../../src/app/ViewHost");
    const model = {
      activeTab: "sessiongraph", online: true, sgSyncing: true, rooms: [], peers: [],
      sgProgress: { phase: "parsing", processed_sessions: 1, total_sessions: 4 },
      navigate: vi.fn(), handleOpenWizard: vi.fn(), federationStatus: { hubs: [] },
    };
    const desktop = { ...model, scopeId: 1, route: { tab: model.activeTab }, sleeping: false };
    const html = renderToStaticMarkup(h(PreferencesProvider, null,
      h(DesktopProvider, { value: desktop }, h(UiTooltipProvider, null, h(ViewHost, { model })))));
    expect(html.includes("gm-workbench")).toBe(enabled === undefined);
    expect(html.includes("data-query-layout")).toBe(enabled === "0");
    expect(html.match(/role="progressbar"/g)).toHaveLength(1);
    expect(html).toContain('aria-valuenow="29"');
  }
});
