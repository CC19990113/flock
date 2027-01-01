import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../PreferencesContext";
import type { ModuleStatusSnapshot } from "../../types";
import { ModulesPage } from "./ModulesPage";
import { canSubmitWorktree, getModuleState, isModuleAvailable, setModuleBusy, setModulesSnapshot } from "./store";
import { createModuleRequests } from "./requests";

const SAMPLE_MODULES: ModuleStatusSnapshot[] = [
  {
    id: "worktree",
    descriptor: {
      id: "worktree",
      display_name: "Git Worktree",
      description: "Isolated Git worktree management with CoW artifacts.",
      npm_package: "@flock-hub/worktree",
      binary_name: "flock-worktree",
      cli_aliases: ["wt"],
      standalone_capable: true,
      dependencies: [],
      mcp_tools: ["flock_worktree"],
    },
    installed: true,
    enabled: true,
    running: true,
    install_source: "npm",
    binary_path: "/opt/bin/flock-worktree",
    version: "0.4.0-beta.7",
    latest_version: "0.4.0-beta.8",
    update_available: true,
    installing: false,
    install_progress: null,
    last_error: null,
    existing_data_detected: false,
    existing_data_count: null,
    port: 48123,
  },
  {
    id: "memory",
    descriptor: {
      id: "memory",
      display_name: "Memory v2",
      description: "Markdown Memory Vault and Auto-Dream consolidation.",
      npm_package: "@flock-hub/memory",
      binary_name: "flock-memory",
      cli_aliases: [],
      standalone_capable: true,
      dependencies: ["sessiongraph (optional: Vault works standalone)"],
      mcp_tools: ["flock_memory"],
    },
    installed: false,
    enabled: false,
    running: false,
    install_source: null,
    binary_path: null,
    version: null,
    latest_version: null,
    update_available: false,
    installing: false,
    install_progress: null,
    last_error: null,
    existing_data_detected: true,
    existing_data_count: 14,
    port: null,
  },
  {
    id: "iroh",
    descriptor: {
      id: "iroh",
      display_name: "Iroh P2P Gateway",
      description: "QUIC-based NAT traversal gateway for federation.",
      npm_package: "@flock-hub/iroh-gateway",
      binary_name: "flock-iroh-gateway",
      cli_aliases: [],
      standalone_capable: false,
      dependencies: ["federation"],
      mcp_tools: [],
    },
    installed: false,
    enabled: false,
    running: false,
    install_source: null,
    binary_path: null,
    version: null,
    latest_version: null,
    update_available: false,
    installing: true,
    install_progress: 62,
    last_error: "download interrupted",
    existing_data_detected: false,
    existing_data_count: null,
    port: null,
  },
];

describe("modules feature", () => {
  beforeEach(() => { vi.stubGlobal("navigator", { language: "en-US" }); });
  afterEach(() => setModulesSnapshot(null));

  it("blocks an existing isolation choice until explicitly cancelled or restored", () => {
    setModulesSnapshot(SAMPLE_MODULES);
    expect(canSubmitWorktree(true)).toBe(true);
    setModuleBusy("worktree", true);
    expect(canSubmitWorktree(true)).toBe(false);
    setModuleBusy("worktree", false);
    setModulesSnapshot([{ ...SAMPLE_MODULES[0], enabled: false }]);
    expect(canSubmitWorktree(true)).toBe(false);
    expect(canSubmitWorktree(false)).toBe(true);
    setModulesSnapshot(null);
    expect(getModuleState().status).toBe("unloaded");
    expect(canSubmitWorktree(true)).toBe(false);
    setModulesSnapshot(null, "error");
    expect(getModuleState().status).toBe("error");
    expect(canSubmitWorktree(true)).toBe(false);
    setModulesSnapshot(null, "legacy");
    expect(canSubmitWorktree(true)).toBe(true);
    setModulesSnapshot([]);
    expect(getModuleState().status).toBe("ready");
    expect(canSubmitWorktree(true)).toBe(false);
    setModulesSnapshot(SAMPLE_MODULES);
    expect(canSubmitWorktree(true)).toBe(true);
  });

  it("requires installed, enabled and running worktree and vault sidecars", () => {
    expect(isModuleAvailable(null, "worktree")).toBe(false);
    expect(isModuleAvailable(undefined, "memory")).toBe(false);
    for (const id of ["memory", "worktree"] as const) {
      const row = { ...SAMPLE_MODULES[0], id };
      expect(isModuleAvailable([{ ...row, running: false }], id)).toBe(false);
      expect(isModuleAvailable([{ ...row, installing: true }], id)).toBe(false);
      expect(isModuleAvailable([row], id)).toBe(true);
    }
    expect(isModuleAvailable(SAMPLE_MODULES, "worktree")).toBe(true);
    expect(isModuleAvailable(SAMPLE_MODULES, "memory")).toBe(false);
    expect(isModuleAvailable(SAMPLE_MODULES, "iroh")).toBe(false);
    expect(
      isModuleAvailable(
        [{ ...SAMPLE_MODULES[0], enabled: false }],
        "worktree"
      )
    ).toBe(false);
  });

  it.each(["path", "custom"] as const)("does not offer managed actions for %s binaries", source => {
    const html = renderToStaticMarkup(createElement(PreferencesProvider, null,
      createElement(ModulesPage, {
        online: true, loading: false, error: null, busyById: {},
        modules: [{ ...SAMPLE_MODULES[0], install_source: source }],
        onRefresh: vi.fn(), onInstall: vi.fn(), onUpdate: vi.fn(),
        onUninstall: vi.fn(), onToggleEnabled: vi.fn(),
      }),
    ));
    expect(html).toContain("Externally managed");
    expect(html).not.toContain("Uninstall");
    expect(html).not.toContain(">Update");
  });

  it("renders all three module cards with badges, existing-data banner, progress, and errors", () => {
    const html = renderToStaticMarkup(
      createElement(
        PreferencesProvider,
        null,
        createElement(ModulesPage, {
          online: true,
          modules: SAMPLE_MODULES,
          loading: false,
          error: null,
          busyById: {},
          onRefresh: vi.fn(),
          onInstall: vi.fn(),
          onUpdate: vi.fn(),
          onUninstall: vi.fn(),
          onToggleEnabled: vi.fn(),
        })
      )
    );

    expect(html).toContain("Git Worktree");
    expect(html).toContain("@flock-hub/worktree");
    expect(html).toContain("wt");
    expect(html).toContain("flock_worktree");
    expect(html).toContain("v0.4.0-beta.7");
    expect(html).toContain("48123");
    expect(html).toContain("Update 0.4.0-beta.8");

    expect(html).toContain("Memory v2");
    expect(html).toContain("@flock-hub/memory");
    expect(html).toContain("Existing data detected (14)");
    expect(html).toContain("flock_memory");

    expect(html).toContain("Iroh P2P Gateway");
    expect(html).toContain("federation");
    expect(html).toContain("Installing (62%)");
    expect(html).toContain("download interrupted");
  });
});

describe("scope-bound module requests", () => {
  const installed = SAMPLE_MODULES[0];
  const accepted = { ...installed, installing: true };
  function setup() {
    const options = {
      list: vi.fn(async () => SAMPLE_MODULES),
      inScope: vi.fn(() => true),
      legacy: (error: unknown) => error === 404 || error === 405,
      onRead: vi.fn(), onLoading: vi.fn(), onBusy: vi.fn(),
    };
    const requests = createModuleRequests(options);
    return { ...requests, ...options, notify: vi.fn() };
  }

  afterEach(() => { vi.useRealTimers(); });

  it("accepts once, waits past installing and startup, and rejects duplicate clicks", async () => {
    vi.useFakeTimers();
    const q = setup();
    q.list.mockResolvedValueOnce([accepted]).mockResolvedValueOnce([{ ...installed, running: false }]);
    const post = vi.fn(async () => accepted);
    const first = q.run("worktree", "install", post, q.notify);
    await q.run("worktree", "install", post, q.notify);
    await vi.advanceTimersByTimeAsync(1000);
    expect(post).toHaveBeenCalledTimes(1);
    expect(q.notify.mock.calls).toEqual([[{ status: "accepted" }]]);
    expect(q.onBusy).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1000);
    await first;
    expect(q.notify).toHaveBeenLastCalledWith({ status: "complete" });
    expect(q.onBusy).toHaveBeenLastCalledWith("worktree", undefined);
  });

  it("does not count the pre-POST snapshot as completion and shares concurrent reads", async () => {
    const q = setup();
    let finish!: (rows: ModuleStatusSnapshot[]) => void;
    q.list.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const before = q.refresh();
    expect(q.refresh()).toBe(before);
    const a = q.run("worktree", "enable", async () => installed, q.notify);
    const b = q.run("memory", "disable", async () => SAMPLE_MODULES[1], q.notify);
    await Promise.resolve();
    finish([installed]);
    q.list.mockResolvedValue([{ ...installed, last_error: "failed" }, { ...SAMPLE_MODULES[1], installed: true }]);
    await Promise.all([before, a, b]);
    expect(q.list).toHaveBeenCalledTimes(2);
    expect(q.notify).toHaveBeenCalledWith({ status: "error", message: "failed" });
    expect(q.notify).toHaveBeenCalledWith({ status: "complete" });
  });

  it("separates POST errors, unsupported lists, and unconfirmed refresh failures", async () => {
    const q = setup();
    await q.run("worktree", "enable", async () => { throw new Error("rejected"); }, q.notify);
    expect(q.notify).toHaveBeenCalledWith({ status: "error", message: "rejected" });
    await q.refresh();
    q.list.mockRejectedValueOnce(new Error("offline"));
    await q.run("worktree", "enable", async () => installed, q.notify);
    expect(q.onRead).toHaveBeenLastCalledWith({ status: "error", message: "offline" });
    expect(q.notify).toHaveBeenLastCalledWith({ status: "unconfirmed" });
    for (const code of [404, 405, 403, 503]) {
      q.list.mockRejectedValueOnce(code);
      expect((await q.refresh()).status).toBe(code === 404 || code === 405 ? "legacy" : "error");
    }
  });

  it("does not unlock a new request from an old finally or notify after a scope change", async () => {
    const q = setup();
    let resolveOld!: (value: ModuleStatusSnapshot) => void;
    const old = q.run("worktree", "install", () => new Promise(resolve => { resolveOld = resolve; }), q.notify);
    q.reset();
    const next = q.run("worktree", "enable", async () => installed, q.notify);
    resolveOld(accepted);
    await old;
    expect(q.onBusy.mock.calls).toEqual([["worktree", "install"], ["worktree", "enable"]]);
    q.inScope.mockReturnValue(false);
    await next;
    expect(q.notify).not.toHaveBeenCalled();
  });

  it("times out rather than reporting a stopped module as started", async () => {
    vi.useFakeTimers();
    const q = setup();
    q.list.mockResolvedValue([{ ...installed, running: false }]);
    const running = q.run("worktree", "enable", async () => installed, q.notify);
    await vi.advanceTimersByTimeAsync(61_000);
    await running;
    expect(q.notify.mock.calls).toEqual([[{ status: "timeout" }]]);
  });

  it("requires stable restarted state and respects disabled updates", async () => {
    vi.useFakeTimers();
    const q = setup();
    const disabled = { ...installed, enabled: false, running: false };
    q.list.mockResolvedValue([disabled]);
    const running = q.run("worktree", "update", async () => ({ ...disabled, installing: true }), q.notify);
    await vi.advanceTimersByTimeAsync(1000);
    await running;
    expect(q.notify.mock.calls).toEqual([[{ status: "accepted" }], [{ status: "complete" }]]);
  });
});
