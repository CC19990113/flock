import { act, StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { Controller } from "../../../src/app/controller";
import type { LogsPageProps } from "../../../src/features/logs";
import type { WsUiEvent } from "../../../src/types";
import { command, commandPage, federation, status } from "../shared/data";

vi.mock("../../../src/PreferencesContext", async () => {
  const t = (await import("../../../src/i18n")).getMessages("en");
  return { usePreferences: () => ({ t, resolvedLocale: "en" }) };
});
vi.mock("sonner", () => ({ toast: { info: vi.fn(), dismiss: vi.fn() } }));

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
});

it("waits for a successful legacy retry and ignores reads from a retired scope", async () => {
  const { trackCommandLogRead, waitForCommandLogPage } = await import("../../../src/runtime/commandLogs");
  const { resetScope } = await import("../../../src/runtime/scope");
  const empty = commandPage(new URLSearchParams(), 0);
  const retired = vi.fn();
  const detach = waitForCommandLogPage(retired);
  const late = trackCommandLogRead(Promise.resolve(empty));
  resetScope();
  await late;
  await Promise.resolve();
  expect(retired).not.toHaveBeenCalled();

  const events: string[] = [];
  const stop = waitForCommandLogPage(() => events.push("ready"));
  detach();
  try {
    await expect(trackCommandLogRead(Promise.reject(new Error("failed read")))).rejects.toThrow("failed read");
    expect(events).toEqual([]);
    const retry = trackCommandLogRead(Promise.resolve(empty));
    await retry.then(() => events.push("history"));
    await trackCommandLogRead(Promise.resolve(empty));
    expect(events).toEqual(["history", "ready"]);
  } finally {
    stop();
  }
});

it("drops the prefix through the last clear if navigation interrupts delivery", async () => {
  const { createCommandLogQueue } = await import("../../../src/runtime/commandLogs");
  const { getScopeId } = await import("../../../src/runtime/scope");
  const queue = createCommandLogQueue(getScopeId());
  const first = vi.fn();
  const leave = queue.subscribe(first);
  for (const seq of [1, 2, 3]) {
    queue.enqueue({ type: "command_logged", payload: command(seq) });
    if (seq !== 3) queue.enqueue({ type: "command_logs_cleared" });
  }
  expect(first).toHaveBeenCalledTimes(1);
  leave();
  queue.acknowledge(first.mock.calls[0][0]);
  const second = vi.fn();
  const stop = queue.subscribe(second);
  expect(second.mock.calls).toEqual([[{ liveEntry: command(3), clearSignal: 0 }]]);
  queue.acknowledge(second.mock.calls[0][0]);
  stop();
  queue.subscribe(first)();
  expect(first).toHaveBeenCalledTimes(1);
});

it.each([undefined, "0", "1"])("delivers batched socket frames to the logs route in order (OPERATIONS=%s)", async operations => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", "1");
  vi.stubEnv("VITE_FLOCK_UI_OPERATIONS", operations);
  const { useDesktopController } = await import("../../../src/app/controller");
  const { routes } = await import("../../../src/app/routes");
  const { getScopeId, resetScope, subscribeWs } = await import("../../../src/runtime/scope");
  const { toast } = await import("sonner");
  const backend = await import("../../../src/api");
  const logs = await import("../../../src/features/logs");
  const legacy = await import("../../../src/components/LogsView");
  const Page = routes.logs.Page;
  const delivered: (number | "clear")[] = [];
  let state = logs.initialLogPageState;

  // Probe the two existing prop effects at the page boundary. A render attempt
  // is not a delivery, and a repeated id may carry an updated payload.
  function Probe({ online, dataSource, liveEntry, clearSignal }: Partial<LogsPageProps>) {
    useEffect(() => {
      if (online) void (dataSource ?? backend.api).getCommandLogs({ limit: 200 });
    }, [online, dataSource]);
    useEffect(() => {
      if (!liveEntry) return;
      delivered.push(liveEntry.seq);
      state = logs.reduceLogPage(state, { type: "command_logged", payload: liveEntry });
    }, [liveEntry]);
    useEffect(() => {
      if (!clearSignal) return;
      delivered.push("clear");
      state = logs.reduceLogPage(state, { type: "command_logs_cleared" });
    }, [clearSignal]);
    return <></>;
  }
  vi.spyOn(logs, "LogsPage").mockImplementation(Probe);
  vi.spyOn(legacy, "LogsView").mockImplementation(Probe);

  const sockets: Socket[] = [];
  class Socket {
    onmessage!: (frame: { data: string }) => void;
    close = vi.fn();
    constructor() { sockets.push(this); }
    send(event: WsUiEvent) { this.onmessage({ data: JSON.stringify(event) }); }
  }
  const empty = () => Response.json(commandPage(new URLSearchParams(), 0));
  const reads = vi.fn(async () => empty());
  const online = Promise.withResolvers<void>();
  vi.stubGlobal("WebSocket", Socket);
  vi.stubGlobal("fetch", async (url: string) => {
    switch (new URL(url).pathname) {
      case "/api/v1/logs/commands": return reads();
      case "/healthz": return Response.json({ ok: true, pid: 1 });
      case "/api/v1/status":
        await online.promise;
        return Response.json({ ...status, peers: [] });
      case "/api/v1/federation/status": return Response.json(federation);
      default: return Response.json([]);
    }
  });
  vi.spyOn(backend, "getAuthToken").mockReturnValue("synthetic");
  const doc = Object.assign(new EventTarget(), { nodeType: 9 });
  const container = Object.assign(new EventTarget(), { nodeType: 1, tagName: "DIV", ownerDocument: doc });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc, HTMLIFrameElement: class {}, location: { search: "" },
  }));
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const root = createRoot(container as unknown as HTMLElement);
  let model!: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return model.activeTab === "logs" ? <Page model={model} /> : null;
  }
  try {
    await act(async () => root.render(<StrictMode><Screen /></StrictMode>));
    await act(async () => model.navigate({ tab: "logs" }));
    await act(async () => online.resolve());
    expect(sockets).toHaveLength(1);
    expect(reads).toHaveBeenCalledTimes(1);
    const socket = sockets[0];
    const push = (seq: number) => socket.send({ type: "command_logged", payload: command(seq) });
    const listener = vi.fn();
    const stop = subscribeWs(listener);
    const sent = [51, 52, 53, 54, 55, 56];
    await act(async () => {
      sent.forEach(push);
      socket.send({ type: "goal_attention", payload: {
        kind: "progress", goal_id: "goal", room_id: "room", goal_title: "test", message: "progress",
      } });
    });
    expect(delivered).toEqual(sent);
    expect(state.entries.map(row => row.seq)).toEqual([...sent].reverse());
    expect(listener).toHaveBeenCalledTimes(7);
    expect(toast.info).toHaveBeenCalledTimes(1);
    stop();

    await act(async () => {
      push(57);
      socket.send({ type: "command_logs_cleared" });
      push(58);
      socket.send({ type: "command_logged", payload: { ...command(58), output: "updated" } });
      push(59);
    });
    expect(delivered).toEqual([...sent, 57, "clear", 58, 58, 59]);
    expect(state.entries).toEqual([command(59), { ...command(58), output: "updated" }]);
    expect(sockets).toHaveLength(1);
    expect(reads).toHaveBeenCalledTimes(1);

    // An off-page clear retires only older frames. StrictMode restarts the
    // read on mount, and the legacy view ignores pushes until it has a list.
    await act(async () => model.navigate({ tab: "rooms" }));
    delivered.length = 0;
    const stale = Promise.withResolvers<Response>();
    const fresh = Promise.withResolvers<Response>();
    reads.mockReturnValueOnce(stale.promise).mockReturnValueOnce(fresh.promise);
    await act(async () => {
      push(60);
      socket.send({ type: "command_logs_cleared" });
      push(61);
      push(62);
      model.navigate({ tab: "logs" });
    });
    await act(async () => {
      push(63);
      stale.resolve(empty());
    });
    if (operations === "0") expect(delivered).toEqual([]);
    await act(async () => fresh.resolve(empty()));
    expect(delivered).toEqual([61, 62, 63]);

    const burst = Array.from({ length: 120 }, (_, i) => i + 64);
    await act(async () => burst.forEach(push));
    expect(delivered).toEqual([61, 62, 63, ...burst]);
    expect(sockets).toHaveLength(1);

    await act(async () => model.navigate({ tab: "rooms" }));
    await act(async () => {
      push(184);
      resetScope();
      push(185);
    });
    const retired = vi.fn();
    model.commandLogs.subscribe(retired)();
    expect(retired).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    resetScope();
  }
}, 15_000);
