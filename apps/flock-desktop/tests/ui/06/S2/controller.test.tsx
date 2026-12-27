import { act } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { api } from "../../../../src/api";
import { useDesktopController, type Controller } from "../../../../src/app/controller";
import { OverlayHost } from "../../../../src/app/OverlayHost";
import { DesktopProvider, type LegacyOverlayProps } from "../../../../src/runtime";
import { getScopeId } from "../../../../src/runtime/scope";
import type { useConnection } from "../../../../src/runtime/connection";
import { useSyncWizard, type Wizard } from "../../../../src/features/sessiongraph/sync/view/useSyncWizard";
import { active } from "./cases";
import { createHost } from "./mount";

let connection: Parameters<typeof useConnection>[0];
let model: Controller;
let wizard: Wizard;
let overlay: LegacyOverlayProps["sync"];

vi.mock("../../../../src/runtime/connection", () => ({
  useConnection: (next: typeof connection) => { connection = next; },
}));
vi.mock("../../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../../src/PreferencesContext", async () => {
  const t = (await import("../../../../src/i18n")).getMessages("en");
  return { usePreferences: () => ({ t, resolvedLocale: "en", reducedMotion: false }) };
});
vi.mock("../../../../src/app/features", () => ({ features: { shell: false }, operationsEnabled: false }));
vi.mock("../../../../src/components/OnboardingWizard", () => ({ OnboardingWizard: () => null }));
vi.mock("sonner", () => ({ Toaster: () => null, toast: {} }));
vi.mock("../../../../src/components/SessionGraphWizard", () => ({
  SessionGraphWizard: (props: typeof overlay) => {
    overlay = props;
    return props.isOpen ? <WizardProbe /> : null;
  },
}));
function WizardProbe() {
  wizard = useSyncWizard(overlay);
  return null;
}
function Screen() {
  model = useDesktopController(getScopeId());
  return <DesktopProvider value={model.desktop}><OverlayHost model={model} /></DesktopProvider>;
}
const setup = { initialized: false, enabled_sources: [], syncing: false, updated_at: 0 };
const row = { source: "demo", display_name: "Demo", available: true, session_count: 1,
  total_bytes: 2, workspaces_sample: [], root_path: "/demo" };
const push = (run_id: string, phase: string) => connection.receive({
  type: "session_graph_progress", payload: { ...active.progress, phase, run_id },
});
const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
async function connect() {
  const host = createHost();
  await host.render(<Screen />);
  await act(async () => connection.setOnline(true));
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue(setup);
  vi.spyOn(api, "discoverSessionGraph").mockResolvedValue([row]);
});

it("hands a shortcut off to setup, forwards POST identity and preserves a fast resync terminal", async () => {
  await connect();
  expect(model.wizardOpen).toBe(false);
  await act(async () => model.finishOnboarding("sessiongraph"));
  expect(model.activeTab).toBe("sessiongraph");
  expect(overlay.isOpen).toBe(true);
  expect(wizard.canStart).toBe(true);
  const post = vi.spyOn(api, "startSessionGraphSync").mockResolvedValueOnce({ started: true, run_id: "first" });
  await act(async () => { await wizard.handleStartSync(); });
  expect(model.sgRun).toMatchObject({ expectedRunId: "first", active: true, progress: null });
  expect(model.sgSyncing).toBe(true);
  await act(async () => { push("first", "done"); push("first", "parsing"); });
  expect(wizard.stage).toBe("done");
  await act(async () => wizard.runDiscovery());
  const next = Promise.withResolvers<{ started: boolean; run_id: string }>();
  post.mockReturnValueOnce(next.promise);
  await act(async () => { void wizard.handleStartSync(); });
  await act(async () => { push("second", "done"); push("first", "error"); push("second", "writing"); });
  expect(model.sgProgress?.run_id).toBe("first");
  await act(async () => next.resolve({ started: true, run_id: "second" }));
  expect(model.sgRun).toMatchObject({ expectedRunId: "second", active: false, progress: { phase: "done" } });
  expect(wizard.stage).toBe("done");
  expect(wizard.progress).toBe(model.sgProgress);
  await act(async () => wizard.runDiscovery());
  post.mockResolvedValueOnce({ started: true, run_id: "third" });
  await act(async () => { await wizard.handleStartSync(); });
  expect(model.sgSyncing).toBe(true);
  expect(model.sgProgress).toBeNull();
  expect(wizard.status).toMatchObject({ running: true, value: null, phase: null });
});

it("allows only three backoff retries and a manual retry invalidates a pending failure", async () => {
  const read = vi.mocked(api.sessionGraphSetup).mockRejectedValue(new Error("setup unavailable"));
  await connect();
  expect(model.sgRun.setupError).toContain("setup unavailable");
  for (const [i, delay] of [1000, 2000, 4000].entries()) {
    await advance(delay - 1);
    expect(read).toHaveBeenCalledTimes(i + 1);
    await advance(1);
    expect(read).toHaveBeenCalledTimes(i + 2);
  }
  await advance(60000);
  expect(read).toHaveBeenCalledTimes(4);
  const late = Promise.withResolvers<typeof setup>();
  read.mockReturnValueOnce(late.promise).mockResolvedValueOnce(setup);
  await act(async () => model.retrySetup());
  await act(async () => model.retrySetup());
  await act(async () => late.reject(new Error("out of date")));
  await advance(60000);
  expect(read).toHaveBeenCalledTimes(6);
  expect(model.sgRun.setupError).toBeNull();
  expect(model.sgSetup).toBe(setup);
});

it("keeps polling after errors, drops stale HTTP and wrong IDs and stops on a matching cancellation", async () => {
  vi.mocked(api.sessionGraphSetup).mockResolvedValue({ ...setup, syncing: true, progress: active.progress });
  const stale = Promise.withResolvers<typeof active>();
  const poll = vi.spyOn(api, "sessionGraphSyncStatus")
    .mockRejectedValueOnce(new Error("poll failed"))
    .mockResolvedValueOnce(active)
    .mockReturnValueOnce(stale.promise)
    .mockResolvedValueOnce({ syncing: false, progress: { ...active.progress, phase: "done", run_id: "older" } })
    .mockResolvedValueOnce({ syncing: true, progress: { ...active.progress, phase: "cancelled" } });
  await connect();
  await advance(450);
  expect(model.sgRun.pollError).toContain("poll failed");
  await advance(450);
  expect(model.sgRun.pollError).toBeNull();
  await advance(450);
  await act(async () => {
    push(active.progress.run_id, "writing");
    push(" ", "error");
    stale.resolve(active);
  });
  await advance(450);
  expect(model.sgProgress?.phase).toBe("writing");
  expect(model.sgSyncing).toBe(true);
  await advance(450);
  expect(model.sgSyncing).toBe(false);
  expect(model.sgProgress?.phase).toBe("cancelled");
  await advance(5000);
  expect(poll).toHaveBeenCalledTimes(5);
});

it("recovers from discovery failure and rejects a blank start response", async () => {
  vi.mocked(api.discoverSessionGraph).mockRejectedValueOnce(new Error("scan unavailable"));
  vi.spyOn(api, "startSessionGraphSync").mockResolvedValue({ started: true, run_id: "  " });
  await connect();
  await act(async () => model.skipOnboarding());
  expect(wizard.discoverError).toBe("scan unavailable");
  expect(wizard.canStart).toBe(false);
  await act(async () => wizard.runDiscovery());
  await act(async () => { await wizard.handleStartSync(); });
  expect(wizard.startError).toBe(wizard.messages.startFailed);
  expect(model.sgRun).toMatchObject({ active: false, pending: null, expectedRunId: null });
});
