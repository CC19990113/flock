import { mergeWarnings, readFeedPage } from "../../../src/features/sessiongraph/query/model/feed";
import { reduceQuery, type QueryState } from "../../../src/features/sessiongraph/query/model";
import { validTrace } from "../../../src/components/memory/inspectorDecoder";
import { parseMarkdownLite } from "../../../src/components/memory/MarkdownLite";
import { SessionGraphRingParticles } from "../../../src/components/SessionGraphRingParticles";
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { initialSyncRun, reduceSyncRun, selectProgress, sourceProgress } from "../../../src/features/sessiongraph/sync/model";
import type { SessionGraphProgressPayload } from "../../../src/types";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";

it.each([
  { shell: undefined, sessiongraph: undefined, memory: true },
  { shell: undefined, sessiongraph: "1", memory: true },
  { shell: "1", sessiongraph: "1", memory: true },
  { shell: undefined, sessiongraph: "0", memory: false },
  { shell: undefined, sessiongraph: "invalid", memory: false },
  { shell: "0", sessiongraph: "1", memory: true },
  { shell: "invalid", sessiongraph: "1", memory: true },
])("selects the memory workbench for SHELL=$shell SESSIONGRAPH=$sessiongraph", { timeout: 30000 }, async ({
  shell, sessiongraph, memory,
}) => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shell);
  vi.stubEnv("VITE_FLOCK_UI_SESSIONGRAPH", sessiongraph);
  const { features } = await import("../../../src/app/features");
  const { routes } = await import("../../../src/app/routes");

  expect(features.sessiongraph).toBe(sessiongraph === undefined || sessiongraph === "1");
  const { Brain } = await import("lucide-react");
  expect(routes.sessiongraph.icon).toBe(Brain);
  expect(routes.sessiongraph.Page.name).toBe(memory ? "SessionGraph" : "SessionGraphQuery");
  if (shell === undefined && sessiongraph === undefined) {
    vi.stubGlobal("navigator", { language: "en-US" });
    const { PreferencesProvider } = await import("../../../src/PreferencesContext");
    const { useDesktopController } = await import("../../../src/app/controller");
    const { getScopeId } = await import("../../../src/runtime/scope");
    const { UiTooltipProvider } = await import("../../../src/components/ui/Tooltip");
    const Page = routes.sessiongraph.Page;
    function Screen() {
      return <Page model={useDesktopController(getScopeId())} />;
    }
    const html = renderToStaticMarkup(<PreferencesProvider>
      <UiTooltipProvider><Screen /></UiTooltipProvider>
    </PreferencesProvider>);
    expect(html).toContain("gm-workbench");
    expect(html).not.toContain("data-query-layout");
  }
});

function frame(phase: string, run_id = "first"): SessionGraphProgressPayload {
  return { phase, run_id, total_sessions: 10, processed_sessions: 2, elapsed_ms: 10,
    entries_indexed: 2, per_source: [], recent_items: [] };
}

describe("SG-R2 sync", () => {
  it.each(["done", "error"])("accepts a delayed %s once after a provisional stop", phase => {
    const active = reduceSyncRun(initialSyncRun, { type: "started", runId: "first" });
    const stopped = reduceSyncRun(active, { type: "poll", revision: active.revision,
      syncing: false, progress: frame("parsing") });
    expect(stopped.active).toBe(false);
    const push = (name: string) => ({ type: "push" as const, progress: frame(name) });
    expect(reduceSyncRun(stopped, push("writing"))).toBe(stopped);
    const final = reduceSyncRun(stopped, push(phase));
    expect(final.progress?.phase).toBe(phase);
    expect(reduceSyncRun(final, push("cancelled"))).toBe(final);
    const fresh = reduceSyncRun(stopped, { type: "started", runId: "second" });
    expect(reduceSyncRun(fresh, push(phase))).toBe(fresh);
  });

  it("stops motion on cancellation, reduced motion or a hidden window", () => {
    const view = { foreground: true, visible: true, reducedMotion: false };
    const snapshot = { syncing: true, progress: frame("parsing") };
    expect(selectProgress(snapshot, view).animate).toBe(true);
    expect(selectProgress(snapshot, { ...view, reducedMotion: true })).toMatchObject({ running: true, animate: false });
    expect(selectProgress(snapshot, { ...view, foreground: false }).animate).toBe(false);
    expect(selectProgress({ ...snapshot, progress: frame("cancelled") }, view))
      .toMatchObject({ phase: "cancelled", terminal: true, running: false, animate: false });
  });

  it("preserves a failed source when the overall task finishes", () => {
    expect(sourceProgress({ source: "local", status: "error", processed: 2, discovered: 10, entries: 0 }, true))
      .toEqual({ done: false, value: 20, status: "error" });
  });
});

const dom = describe.runIf(typeof document !== "undefined");
const pass = ({ children }: { children?: ReactNode }) => <>{children}</>;
const labels = new Proxy<Record<string, unknown>>({
  quickQueries: [], entryKinds: {}, sources: {}, phaseLabels: {}, sourceStatus: {},
  vault: { title: "Vault" }, sendMemory: {
    strategy: { auto: "Auto", new: "New", existing: "Existing" }, shared: "Shared", timeout: "Timeout",
    error: "{error}", characters: "{chars}", bytes: "{bytes}", overLimit: "Too long",
  },
}, { get: (target, key: string) => target[key] ?? key });

function mockScreen(api: object) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: vi.fn() });
  vi.doMock("../../../src/api", () => ({ api, ApiError: Error, formatBytes: String, formatDateTime: String }));
  vi.doMock("../../../src/i18n", () => ({
    fmt: (s: string, fields: Record<string, string>) => s.replace(/\{(\w+)\}/g, (_, k) => fields[k]),
  }));
  vi.doMock("../../../src/PreferencesContext", () => ({
    usePreferences: () => ({ t: { sessiongraph: labels, wizard: labels, app: labels, modules: labels }, resolvedLocale: "en" }),
  }));
  vi.doMock("../../../src/components/ui/Tooltip", () => ({ UiTooltip: pass, UiTooltipProvider: pass }));
  vi.doMock("../../../src/components/Dropdown", () => ({ SelectDropdown: () => null }));
  vi.doMock("../../../src/components/ui/Dialog", () => ({
    ModalDialog: ({ open, children, footer }: { open: boolean; children: ReactNode; footer: ReactNode }) =>
      open ? <div role="dialog">{children}{footer}</div> : null,
  }));
}

let screenRoot: Root | undefined;
let host: HTMLDivElement;
async function show(node: ReactNode) {
  if (!screenRoot) {
    host = document.body.appendChild(document.createElement("div"));
    screenRoot = createRoot(host);
  }
  await act(async () => screenRoot!.render(node));
}

async function click(selector: string) {
  const el = host.querySelector<HTMLButtonElement>(selector);
  expect(el, selector).toBeTruthy();
  await act(async () => el!.click());
}

afterEach(() => {
  if (screenRoot) {
    act(() => screenRoot!.unmount());
    screenRoot = undefined;
    host.remove();
  }
  vi.doUnmock("../../../src/api");
  vi.doUnmock("../../../src/i18n");
  vi.doUnmock("../../../src/PreferencesContext");
  vi.doUnmock("../../../src/components/ui/Tooltip");
  vi.doUnmock("../../../src/components/Dropdown");
  vi.doUnmock("../../../src/components/ui/Dialog");
  vi.useRealTimers();
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetModules();
});

dom("SG-R2 index", () => {
  it("shows valid failure details even when the sync ends in an error", async () => {
    mockScreen({});
    const { SyncReport } = await import("../../../src/features/sessiongraph/sync/view/SyncReport");
    const report = { failed: [{ path: "skipped.log", reason: "timeout" }], discovered: 2,
      added: 0, updated: 0, removed: 0, skipped: 1, elapsedMs: 1, bytes: 0, entries: 0,
      sessions: 0, workspaces: 0, indexPath: "index" };
    await show(<SyncReport progress={{ ...frame("error"), report }} />);
    expect(host.querySelector("details")?.textContent).toContain("timeout");
    expect(host.textContent).not.toContain("doneSummary");
  });

  it("refreshes exactly once for a completed run even if React batches the syncing flag", async () => {
    const sessionGraphStatus = vi.fn().mockResolvedValue({ indexed: false });
    mockScreen({ sessionGraphStatus });
    const { SessionGraphView } = await import("../../../src/components/SessionGraphView");
    await show(<SessionGraphView online syncing={false} />);
    expect(sessionGraphStatus).toHaveBeenCalledTimes(1);
    await show(<SessionGraphView online syncing={false} completedSyncId="fast-sync" />);
    await show(<SessionGraphView online syncing={false} completedSyncId="fast-sync" />);
    expect(sessionGraphStatus).toHaveBeenCalledTimes(2);
  });

  it("blocks concurrent indexing and exposes partial failures and invalid reports", async () => {
    const querySessionGraph = vi.fn().mockResolvedValueOnce({
      failed: [{ path: "bad.log", reason: "unreadable" }], added: 1, updated: 0, skipped: 1,
      discovered: 3, elapsedMs: 5,
    }).mockResolvedValueOnce({});
    mockScreen({ querySessionGraph, sessionGraphStatus: async () => ({ indexed: false }) });
    const { SessionGraphView } = await import("../../../src/components/SessionGraphView");
    await show(<SessionGraphView online syncing />);
    const trigger = 'button[aria-label="reindexBtn"]';
    await click(trigger);
    expect(querySessionGraph).not.toHaveBeenCalled();
    await show(<SessionGraphView online />);
    await click(trigger);
    expect(host.querySelector("details")?.textContent).toContain("bad.log");
    await click(trigger);
    expect(host.querySelector('[role="alert"]')?.textContent).toMatch(/invalid/i);
  });
});

const session = { source: "local", sessionId: "one", workspace: "", turns: 1, entries: 5, createdAt: 0, lastAt: 1 };
const timeline = { operation: "timeline", sessions: [session], truncated: true, degraded_reason: "limited" };
function queryPage() {
  const state = reduceQuery(undefined, { type: "submit", snapshot: {
    node: "local", mode: "search", query: "", scopeId: 1,
  } });
  return reduceQuery(state, { type: "resolve", ticket: state.list.pending!, response: timeline });
}

describe("SG-R2 query", () => {
  it("keeps reason-only diagnostics and retries stalled offsets without dropping rows", () => {
    expect(mergeWarnings(undefined, { degradedReason: "limited" }).degradedReason).toBe("limited");
    expect(mergeWarnings({ degraded_reason: "limited" }, {}).degradedReason).toBe("limited");
    const first = queryPage();
    expect(first.list.data).toMatchObject({ degradedReason: "limited" });
    const next = reduceQuery(first, { type: "nextPage" });
    const stalled = reduceQuery(next, { type: "resolve", ticket: next.list.pending!, response: timeline });
    expect(stalled.list.status).toBe("cursor-stalled");
    const retry = reduceQuery(stalled, { type: "nextPage" });
    expect(retry.list.pending?.request.offset).toBe(1);
    expect(retry.list.data?.rows).toHaveLength(1);
  });

  it.each([null, 50])("uses the original bound %s and supports both retry directions", boundedEndSeq => {
    let state: QueryState = queryPage();
    state = reduceQuery(state, { type: "openPreview", key: state.list.data!.rows[0].key });
    const response = { operation: "session", session, children: [], usedChars: 1, budgetChars: 10,
      entries: [{ seq: 20, time: 1, kind: "user", text: "message", clipped: false }],
      window: { aroundSeq: 0, startSeq: 20, endSeq: 20, boundedEndSeq, windowTurns: 4, foldTools: true },
      prevSeq: 19, nextSeq: 21, truncated: true };
    state = reduceQuery(state, { type: "resolve", ticket: state.preview!.pending!, response });
    expect(state.preview!.data?.nextSeq).toBe(21);
    for (const type of ["morePreview", "earlierPreview"] as const) {
      const pending = reduceQuery(state, { type });
      const ticket = pending.preview!.pending!;
      expect(ticket.request).toMatchObject(type === "morePreview"
        ? { start_seq: 21, end_seq: boundedEndSeq ?? undefined } : { before_seq: 20 });
      const rejected = reduceQuery(pending, { type: "reject", ticket, message: "offline" });
      expect(rejected.preview?.error).toMatchObject({ direction: type });
      expect(reduceQuery(rejected, { type }).preview?.pending?.request).toEqual(ticket.request);
    }
  });

  it("rejects unsafe file and snippet payloads before rendering", () => {
    expect(() => readFeedPage({ operation: "touched", files: [{ path: "file" }] } as never, 0)).toThrow();
    expect(() => readFeedPage({ operation: "search", hits: [session] } as never, 0)).toThrow();
  });
});

const note = { id: "one", title: "First", scope: "workspace", workspace: "project", kind: "user", content: "draft" };
const snapshot = { notes: [note], total: 2, etag: "v1", warnings: [], memory_md: "" };

dom("SG-R2 memory", () => {
  it("blocks copy and sharing after failing to refresh the tool setting", async () => {
    const api = {
      sessionGraphStatus: async () => ({ indexed: true }),
      querySessionGraph: vi.fn(async ({ operation }) => {
        if (operation === "workspaces") return { workspaces: [] };
        if (operation === "timeline") return timeline;
        return { operation: "session", session, entries: [], children: [], usedChars: 1, budgetChars: 10,
          window: { aroundSeq: null, startSeq: 0, endSeq: 1, windowTurns: null, foldTools: true },
          truncated: false, nextSeq: null };
      }),
    };
    mockScreen(api);
    const { SessionGraphView } = await import("../../../src/components/SessionGraphView");
    await show(<SessionGraphView online />);
    await click("[data-memory-row]");
    const share = host.querySelector<HTMLButtonElement>(".gm-send-header-btn")!;
    expect(share.disabled).toBe(false);
    api.querySessionGraph.mockRejectedValueOnce(new Error("retry"));
    await click(".gm-fold-toggle input");
    expect(share.disabled).toBe(true);
    expect(host.querySelector<HTMLButtonElement>('[aria-label="copyMarkdownBtn"]')!.disabled).toBe(true);
    await click(".gm-inspector-error button");
    expect(share.disabled).toBe(true);
    await act(async () => {
      host.querySelector('[role="tab"]')!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    });
    expect(document.activeElement?.getAttribute("aria-selected")).toBe("true");
    expect(host.querySelector('[role="tabpanel"]:not([hidden])')?.getAttribute("aria-busy")).toBe("false");
  });

  it.each([{ deleted: false, id: "one" }, { deleted: true, id: "two" }])("checks deletion confirmation %#", async result => {
    const vaultDelete = vi.fn().mockResolvedValue(result);
    mockScreen({ vaultDelete, vaultList: async () => snapshot });
    const { MemoryVaultPanel } = await import("../../../src/components/memory/MemoryVaultPanel");
    await show(<MemoryVaultPanel />);
    expect(host.textContent).toContain("partial");
    await click('button[id$="delete"]');
    await click(".btn-danger");
    expect(vaultDelete).toHaveBeenCalledWith("one", { scope: "workspace", workspace: "project", agent: undefined },
      expect.objectContaining({ ifMatch: '"v1"' }));
    expect(host.textContent).not.toContain("Note deleted");
    expect(host.querySelector('[role="alert"]')).toBeTruthy();
  });

  it("keeps the draft across a conflict and returns focus when cancelling deletion", async () => {
    const vaultSave = vi.fn().mockRejectedValue(Object.assign(new Error("conflict"), { status: 412, body: "conflict" }));
    mockScreen({ vaultSave, vaultList: async () => snapshot });
    const { MemoryVaultPanel } = await import("../../../src/components/memory/MemoryVaultPanel");
    await show(<MemoryVaultPanel />);
    await click('button[id$="delete"]');
    const cancel = host.querySelector(".btn-danger + button")!;
    await act(async () => { cancel.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(document.activeElement).toBe(host.querySelector('button[id$="delete"]'));
    await click('button[id$="edit"]');
    const area = host.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area, "local draft");
      area.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click('button[type="submit"]');
    expect(vaultSave).toHaveBeenCalledWith(expect.objectContaining({ content: "local draft" }), expect.anything());
    expect(host.textContent).toContain("Version conflict");
    expect(host.querySelector("textarea")?.value).toBe("local draft");
  });

  it("resets an old preview on refresh and binds apply to the current version", async () => {
    const vaultConsolidate = vi.fn().mockResolvedValueOnce({ dry_run: true, scanned: 1 })
      .mockResolvedValueOnce({ dry_run: false, scanned: 1 });
    mockScreen({ vaultConsolidate, vaultList: async () => snapshot });
    const { MemoryVaultPanel } = await import("../../../src/components/memory/MemoryVaultPanel");
    await show(<MemoryVaultPanel />);
    const action = '.gm-card-foot .gm-quick-row button';
    await click(action);
    expect(host.textContent).toContain("Preview only");
    await click(".gm-recent-section > .gm-card-foot button");
    expect(host.textContent).not.toContain("Preview only");
    await click('input[id$="preview"]');
    await click(action);
    expect(vaultConsolidate).toHaveBeenLastCalledWith({ dry_run: false }, expect.objectContaining({ ifMatch: '"v1"' }));
  });
});

describe("SG-R2 safety", () => {
  it("renders HTML and link syntax only as text, including over-budget input", () => {
    for (const text of ["<script>alert(1)</script> [x](javascript:void(0))", "x".repeat(200001) + "<script>"]) {
      const html = renderToStaticMarkup(parseMarkdownLite({ text }));
      expect(html).not.toMatch(/<script|href=|<a /);
      expect(html).toContain("&lt;script&gt;");
    }
  });

  it("rejects corrupt lineage trees and excessive depth", () => {
    let nodes: unknown[] = [{ session, descendants: [] }];
    expect(validTrace({ operation: "trace", descendants: nodes })).toBe(true);
    for (let i = 0; i < 20; i++) nodes = [{ session, descendants: nodes }];
    expect(validTrace({ operation: "trace", descendants: nodes })).toBe(false);
    expect(validTrace({ operation: "trace", descendants: [null] })).toBe(false);
  });

  it("lays out two rings without the optional segmenter", async () => {
    vi.stubGlobal("Intl", { ...Intl, Segmenter: undefined });
    const { computeOrbitLayout } = await import("../../../src/features/sessiongraph/sync/model/orbit");
    const sources = Array.from({ length: 12 }, (_, index) => ({ source: "来源" + index, processed: 0, discovered: 2 }));
    const layout = computeOrbitLayout(sources);
    expect(layout.rings).toHaveLength(2);
    expect(layout.nodes.every(node => Number.isFinite(node.x + node.y))).toBe(true);
  });
});

dom("SG-R2 animation", () => {
  it("runs a single frame loop only at nonzero size, caps DPR and cleans up", async () => {
    mockScreen({});
    const frames = new Map<number, FrameRequestCallback>();
    let next = 0;
    let width = 0;
    const request = (callback: FrameRequestCallback) => { frames.set(++next, callback); return next; };
    vi.stubGlobal("requestAnimationFrame", request);
    vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id));
    vi.stubGlobal("devicePixelRatio", 16);
    vi.stubGlobal("ResizeObserver", undefined);
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({} as CanvasRenderingContext2D);
    vi.spyOn(HTMLCanvasElement.prototype, "getBoundingClientRect").mockImplementation(() =>
      ({ width, height: 100 } as DOMRect));
    const ring = (active: boolean, isDone = false) =>
      <SessionGraphRingParticles pct={30} active={active} isDone={isDone} isError={false} />;
    await show(ring(true));
    expect(frames.size).toBe(0);
    function resize(value: number) {
      width = value;
      window.dispatchEvent(new Event("resize"));
    }
    resize(100);
    resize(100);
    expect(frames.size).toBe(1);
    expect(host.querySelector("canvas")!.width).toBeLessThanOrEqual(300);
    resize(0);
    expect(frames.size).toBe(0);
    resize(150);
    expect(frames.size).toBe(1);
    await show(ring(false));
    expect(frames.size).toBe(0);
    await show(ring(true));
    await show(ring(true, true));
    resize(120);
    expect(frames.size).toBe(0);
    expect(host.querySelector("canvas")).toBeNull();
  });
});

dom("SG-R2 send", () => {
  it("checks UTF-8 size, retains failed input and ignores a late response after close", async () => {
    let resolve!: (value: { room_id: string }) => void;
    const sendMessage = vi.fn().mockRejectedValueOnce(new Error("delivery failed"))
      .mockImplementation(() => new Promise(done => { resolve = done; }));
    mockScreen({ sendMessage });
    const { SendMemoryDialog, getTextMetrics, MEMORY_MESSAGE_MAX_BYTES } =
      await import("../../../src/components/memory/SendMemoryDialog");
    expect(getTextMetrics("😀")).toEqual({ chars: 1, bytes: 4 });
    const onSent = vi.fn();
    const onClose = vi.fn();
    const payload = { sessionId: "one", source: "local", title: "Title", digestText: "content" };
    const dialog = (text: string) => <SendMemoryDialog open payload={{ ...payload, digestText: text }}
      rooms={[]} peers={[{ id: "peer", display_name: "Peer", online: true } as never]}
      onSent={onSent} onClose={onClose} />;
    await show(dialog("字".repeat(Math.ceil(MEMORY_MESSAGE_MAX_BYTES / 3))));
    const submit = '[aria-busy]';
    expect(host.querySelector<HTMLButtonElement>(submit)?.disabled).toBe(true);
    await show(dialog("content"));
    const area = host.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area, "keep this");
      area.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(submit);
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("delivery failed");
    expect(area.value).toBe("keep this");
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    await click(submit);
    await click(submit);
    expect(sendMessage).toHaveBeenCalledTimes(2);
    await act(async () => { vi.advanceTimersByTime(30000); });
    expect(host.textContent).toContain("Timeout");
    expect(area.value).toBe("keep this");
    await click(submit);
    await act(async () => { (document.activeElement as HTMLButtonElement).click(); });
    expect(onClose).toHaveBeenCalledOnce();
    expect(sendMessage.mock.lastCall![1].signal.aborted).toBe(true);
    await act(async () => resolve({ room_id: "late" }));
    expect(onSent).not.toHaveBeenCalled();
  });
});
