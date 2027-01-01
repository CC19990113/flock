import { act } from "react";
import { afterEach, expect, it, vi } from "vitest";
import * as backend from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import { UiTooltipProvider } from "../../../src/components/ui/Tooltip";
import { ConnectedRoomsWorkspace } from "../../../src/features/rooms/ConnectedRoomsWorkspace";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { DesktopProvider } from "../../../src/runtime";
import { getScopeId, resetScope } from "../../../src/runtime/scope";
import type { ChatMessage, DeliveryRecord, WsUiEvent } from "../../../src/types";
import { federation, message, room, status } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/app/SettingsCenter", () => ({ useSettingsCenter: () => ({ openSettings: vi.fn() }) }));

const { api } = backend;
const other = { ...room, id: "room-b", title: "Room B" };
const rooms = [room, other];
const request: ChatMessage = { ...message, from_peer: "human", content: "First request" };
const incoming = { ...request, id: "incoming", created_at: request.created_at + 1, content: "Follow-up" };
const inB = { ...request, room_id: other.id, id: "in-b", content: "Only in B" };
const queued: DeliveryRecord = {
  id: "delivery-a", room_id: room.id, message_id: request.id, from_peer: request.from_peer,
  target_peer: "reviewer", session_strategy: { kind: "auto" }, status: "queued",
  attempts: 0, created_at: request.created_at, updated_at: request.created_at,
};
const delivered: DeliveryRecord = {
  ...queued, status: "delivered", attempts: 1, updated_at: queued.updated_at + 1,
};

class Socket {
  onopen!: () => void;
  onclose!: () => void;
  onmessage!: (frame: { data: string }) => void;
  close = vi.fn();
  private seq = 0;

  async frame(event: WsUiEvent) {
    await act(async () => this.onmessage({ data: JSON.stringify({ ...event, seq: ++this.seq }) }));
  }

  snapshot(deliveries: DeliveryRecord[]) {
    return this.frame({ type: "snapshot", payload: { paused: false, peers: [], sessions: [], rooms, deliveries } });
  }
}

const writes = [
  "sendMessage", "sendRoomMessage", "retryDelivery", "cancelDelivery", "resolveApproval",
  "createRoom", "updateRoom", "deleteRoom",
] as const;

afterEach(async () => {
  await act(async () => { resetScope(); });
  vi.useRealTimers();
  for (const key of writes) expect(vi.mocked(api[key]).mock.calls.length, key).toBe(0);
  expect(vi.mocked(fetch).mock.calls.length, "unmocked HTTP calls").toBe(0);
});

async function mount(firstHistory: Promise<ChatMessage[]> = Promise.resolve([request])) {
  vi.useFakeTimers();
  const ui = await keyboardHost();
  // React Aria checks the window's element types. The board treats zero size as unmeasured.
  Object.assign(window, { HTMLElement: ui.container.constructor });
  vi.stubGlobal("SVGElement", class {});
  Object.assign(ui.container.constructor.prototype, { offsetWidth: 0, offsetHeight: 0 });
  const sockets: Socket[] = [];
  vi.stubGlobal("WebSocket", class extends Socket {
    constructor() { super(); sockets.push(this); }
  });
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("Unexpected network request")));
  for (const key of writes) vi.spyOn(api, key).mockRejectedValue(new Error("Read-only room"));
  vi.spyOn(backend, "isTauriEnv").mockReturnValue(true);
  vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
  vi.spyOn(api, "status").mockResolvedValue({ ...status, peers: [] });
  // Start the first history read from the WS baseline, never from bootstrap.
  vi.spyOn(api, "listRooms").mockResolvedValue([]);
  const list = vi.spyOn(api, "listDeliveries").mockResolvedValue([]);
  vi.spyOn(api, "listGoals").mockResolvedValue([]);
  vi.spyOn(api, "listSchedules").mockResolvedValue([]);
  vi.spyOn(api, "listModules").mockResolvedValue([]);
  vi.spyOn(api, "listPendingApprovals").mockResolvedValue([]);
  vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("Usage unavailable"));
  const read = vi.spyOn(api, "listRoomMessages")
    .mockReturnValueOnce(firstHistory)
    .mockImplementation(async id => id === room.id ? [request] : [inB]);

  let model!: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return (
      <DesktopProvider value={model.desktop}>
        <ConnectedRoomsWorkspace model={model} />
      </DesktopProvider>
    );
  }
  await ui.render(<PreferencesProvider><UiTooltipProvider><Screen /></UiTooltipProvider></PreferencesProvider>);
  expect(sockets).toHaveLength(1);
  const [first] = sockets;
  await act(async () => first.onopen());
  vi.mocked(api.listRooms).mockResolvedValue(rooms);
  await first.snapshot([queued]);
  list.mockClear().mockResolvedValue([queued]);
  expect(read.mock.calls.map(([id]) => id)).toEqual([room.id]);

  // A board node can collect several messages from the same sender.
  const nodes = () => ui.nodes("button").filter(node => node.hasAttribute("data-flow-node-id"));
  const visibleIds = () => nodes().flatMap(node => node.getAttribute("data-message-ids")?.split(",") ?? [])
    .filter(Boolean).sort();
  async function select(id: string) {
    const row = ui.nodes("button").find(node => node.getAttribute("data-room-id") === id);
    expect(row, "selectable room " + id).toBeDefined();
    await ui.fire(row!, "click");
    expect(model.selectedRoomId).toBe(id);
  }
  function deliveryState() {
    return {
      records: model.deliveries.map(({ id, target_peer, status, updated_at }) =>
        ({ id, target_peer, status, updated_at })),
      board: nodes().map(node => node.getAttribute("data-status")).sort(),
    };
  }
  return { get model() { return model; }, sockets, first, read, list, select, deliveryState, visibleIds };
}

it.each(["HTTP first", "WS first"])("RC-14 merges one history page and duplicate pushes once (%s)", async order => {
  const history = Promise.withResolvers<ChatMessage[]>();
  const app = await mount(history.promise);
  const finish = () => act(async () => history.resolve([request]));
  if (order === "HTTP first") await finish();
  await app.first.frame({ type: "message_created", payload: incoming });
  await app.first.frame({ type: "message_created", payload: incoming });
  if (order === "WS first") {
    expect(app.visibleIds()).toEqual([incoming.id]);
    await finish();
  }
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  expect(app.model.messages).toEqual([request, incoming]);
});

it("RC-14 isolates the active room when A finishes after selecting B", async () => {
  const late = Promise.withResolvers<ChatMessage[]>();
  const app = await mount(late.promise);
  await app.select(other.id);
  expect(app.read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  expect(app.visibleIds()).toEqual([inB.id]);
  await app.first.frame({ type: "message_created", payload: incoming });
  await act(async () => late.resolve([{ ...request, id: "obsolete" }]));
  expect(app.model.selectedRoomId).toBe(other.id);
  expect(app.visibleIds()).toEqual([inB.id]);
  expect(app.model.messages.map(m => m.id).sort()).toEqual([inB.id, incoming.id].sort());

  app.read.mockResolvedValueOnce([request, incoming]);
  await app.select(room.id);
  expect(app.read.mock.calls.map(([id]) => id)).toEqual([room.id, other.id, room.id]);
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
});

it.each(["rejected", "stale"])("RC-14 retains WS messages across a %s history refresh", async outcome => {
  const app = await mount();
  const history = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(history.promise);
  await app.first.frame({ type: "message_created", payload: incoming });
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  await act(async () => app.model.refreshAll());
  expect(app.read).toHaveBeenCalledTimes(2);
  const newer = { ...incoming, id: "newer", content: "One more", created_at: incoming.created_at + 1 };
  await app.first.frame({ type: "message_created", payload: newer });
  const ids = [request.id, incoming.id, newer.id].sort();
  expect(app.visibleIds()).toEqual(ids);
  await act(async () => {
    if (outcome === "rejected") history.reject(new Error("History unavailable"));
    else history.resolve([request]);
  });
  expect(app.model.failedReads.includes("messages")).toBe(outcome === "rejected");
  expect({
    board: app.visibleIds(),
    controller: app.model.messages.map(m => m.id).sort(),
  }).toEqual({ board: ids, controller: ids });
});

type Mounted = Awaited<ReturnType<typeof mount>>;

async function completeDelivery(app: Mounted) {
  expect(app.model.deliveries).toEqual([queued]);
  expect(app.deliveryState().board).toContain("delivering");
  await app.first.frame({ type: "delivery_updated", payload: delivered });
  expect(app.model.deliveries).toEqual([delivered]);
  expect(app.deliveryState().board).toEqual(["completed", "sent"]);
  return app.deliveryState();
}

it("RC-14 ignores an older in-flight delivery list and replay after a newer WS update", async () => {
  const app = await mount();
  const list = Promise.withResolvers<DeliveryRecord[]>();
  app.list.mockReturnValueOnce(list.promise);
  let refresh!: Promise<void>;
  await act(async () => { refresh = app.model.refreshAll(); });
  expect(app.list).toHaveBeenCalledOnce();
  const completed = await completeDelivery(app);
  await act(async () => {
    list.resolve([queued]);
    await refresh;
  });
  expect(app.deliveryState()).toEqual(completed);
  await app.first.frame({ type: "delivery_updated", payload: queued });
  expect(app.deliveryState()).toEqual(completed);
});

it("RC-14 rejects a stale delivery version on a later HTTP refresh", async () => {
  const app = await mount();
  const completed = await completeDelivery(app);
  await act(async () => app.model.refreshAll());
  expect(app.list).toHaveBeenCalledOnce();
  expect(app.deliveryState()).toEqual(completed);
});

it.each(["current", "stale"])("RC-14 keeps the latest delivery across a %s reconnect snapshot", async version => {
  const app = await mount();
  const completed = await completeDelivery(app);
  await act(async () => app.first.onclose());
  expect(app.model.reconnecting).toBe(true);
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  expect(app.sockets).toHaveLength(2);
  const second = app.sockets[1];
  // Hold the recovery poll so the only possible rollback here is the WS snapshot.
  const recovery = Promise.withResolvers<DeliveryRecord[]>();
  app.list.mockReturnValueOnce(recovery.promise);
  await act(async () => second.onopen());
  expect(app.list).toHaveBeenCalledOnce();
  expect(app.deliveryState()).toEqual(completed);
  app.read.mockResolvedValueOnce([request, incoming]);
  await second.snapshot([version === "current" ? delivered : queued]);
  const atSnapshot = app.deliveryState();
  expect(app.model.online).toBe(true);
  expect(app.model.reconnecting).toBe(false);
  expect(app.read).toHaveBeenCalledTimes(2);
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  await act(async () => recovery.resolve([queued]));
  expect(app.deliveryState()).toEqual(atSnapshot);
  expect(atSnapshot).toEqual(completed);
});
