import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { useDesktopController } from "../../../../src/app/controller";
import { getScopeId } from "../../../../src/runtime/scope";
import { getMessages } from "../../../../src/i18n";

const { connection, api } = vi.hoisted(() => ({
  connection: {},
  api: { sessionGraphSetup: vi.fn(), sessionGraphSyncStatus: vi.fn(), listHarnesses: vi.fn() },
}));
vi.mock("../../../../src/api", () => ({ api, isTauriEnv: () => false, getAuthToken: () => "" }));
vi.mock("../../../../src/PreferencesContext", () => ({ usePreferences: () => ({ t: getMessages("en") }) }));
vi.mock("../../../../src/runtime/connection", () => ({ useConnection: options => Object.assign(connection, options) }));
vi.mock("../../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));

// React owns the controller's state, effects, and serial polling. The probe has no DOM children.
it("R19 keeps WebSocket progress and completion when older polls return", async () => {
  const initial = { run_id: "run", phase: "parsing", total_sessions: 4, processed_sessions: 2 };
  const writing = { ...initial, phase: "writing", phase_progress: 50 };
  const done = { ...writing, phase: "done" };
  api.listHarnesses.mockResolvedValue([]);
  api.sessionGraphSetup.mockResolvedValue({ initialized: true, syncing: true, progress: initial });
  let release;
  api.sessionGraphSyncStatus.mockImplementation(() => new Promise(resolve => { release = resolve; }));
  let model;
  function Probe() {
    model = useDesktopController(getScopeId());
    return null;
  }
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", new EventTarget());
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    HTMLIFrameElement: class {}, localStorage: { getItem: () => null },
  }));
  const root = createRoot(Object.assign(new EventTarget(), { nodeType: 1, tagName: "DIV", ownerDocument: document }));
  const push = payload => act(async () => connection.receive({ type: "session_graph_progress", payload }));
  try {
    await act(async () => root.render(createElement(Probe)));
    await act(async () => connection.setOnline(true));
    expect(model.sgProgress).toEqual(initial);
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(api.sessionGraphSyncStatus).toHaveBeenCalledTimes(1);
    await push(writing);
    expect(model.sgProgress).toEqual(writing);
    await act(async () => release({ syncing: false, progress: initial }));
    expect(model.sgProgress).toEqual(writing);
    expect(model.sgSyncing).toBe(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(api.sessionGraphSyncStatus).toHaveBeenCalledTimes(2);
    await push(done);
    await act(async () => release({ syncing: true, progress: writing }));
    expect(model.sgProgress).toEqual(done);
    expect(model.sgSyncing).toBe(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(api.sessionGraphSyncStatus).toHaveBeenCalledTimes(2);
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
