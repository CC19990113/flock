import { act, StrictMode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import type { useHubEvents } from "../../../src/app/useHubEvents";
import { getScopeId, publishWs, resetScope } from "../../../src/runtime/scope";
import type { ChatMessage, StatusResponse, WsUiEvent } from "../../../src/types";
import { createHost } from "../06/S2/mount";
import { federation, message, room, status } from "../shared/data";

let connection: Parameters<typeof useHubEvents>[0];
let model: Controller;
vi.mock("../../../src/app/useHubEvents", () => ({
  useHubEvents: (options: typeof connection) => { connection = options; },
}));
vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/PreferencesContext", () => ({ usePreferences: () => ({ t: {} }) }));

const other = { ...room, id: "room-b" };
const rooms = [room, other];
const snapshot = {
  type: "snapshot", payload: { paused: false, peers: [], sessions: [], rooms, deliveries: [] },
} as const;

function push(event: WsUiEvent) {
  publishWs(getScopeId(), event);
  connection.receive(event);
}
function Screen() {
  model = useDesktopController(getScopeId());
  return null;
}
async function mount() {
  const host = createHost();
  await host.render(<StrictMode><Screen /></StrictMode>);
  return host;
}
const select = (roomId: string) => act(async () => model.navigate({ tab: "rooms", roomId }));
beforeEach(() => {
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
  vi.spyOn(api, "status").mockResolvedValue({ ...status, peers: [] });
  vi.spyOn(api, "listRooms").mockResolvedValue(rooms);
  vi.spyOn(api, "listDeliveries").mockResolvedValue([]);
  vi.spyOn(api, "listGoals").mockResolvedValue([]);
  vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
});
afterEach(() => resetScope());

it("does not rejoin A's old read on A -> B -> A, even when transport ignores abort", async () => {
  const a = Promise.withResolvers<ChatMessage[]>();
  const b = Promise.withResolvers<ChatMessage[]>();
  const next = Promise.withResolvers<ChatMessage[]>();
  const read = vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(a.promise)
    .mockReturnValueOnce(b.promise).mockReturnValueOnce(next.promise);
  const host = await mount();
  await act(async () => push(snapshot));
  const retry = model.messageReads.getSnapshot(room.id).retry;
  await select(other.id);
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await select(room.id);
  expect(read.mock.calls[1][2]?.signal?.aborted).toBe(true);
  expect(read.mock.calls.map(([id]) => id)).toEqual([room.id, other.id, room.id]);
  await act(async () => {
    next.resolve([message]);
    a.resolve([{ ...message, content: "stale" }]);
    b.reject(new Error("late B"));
    await retry();
  });
  expect(read).toHaveBeenCalledTimes(3);
  expect(model.messages).toEqual([message]);
  expect(model.selectedRoomId).toBe(room.id);
  expect(model.failedReads).not.toContain("messages");
  expect(model.messageReads.getSnapshot(room.id)).toMatchObject({ status: "ready", refreshing: false });
  await host.render(null);
  expect(read.mock.calls[2][2]?.signal?.aborted).toBe(true);
});

it("restarts same-room history on snapshot, coalesces polling and retains concurrent pushes once", async () => {
  const old = Promise.withResolvers<ChatMessage[]>();
  const fresh = Promise.withResolvers<ChatMessage[]>();
  const read = vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(old.promise)
    .mockReturnValueOnce(fresh.promise);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => push(snapshot));
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await act(async () => model.refreshAll());
  expect(read).toHaveBeenCalledTimes(2);
  const incoming = { ...message, id: "incoming" };
  await act(async () => {
    push({ type: "message_created", payload: incoming });
    push({ type: "message_created", payload: incoming });
    push({ type: "message_created", payload: { ...message, room_id: other.id } });
    fresh.resolve([message, message]);
    old.resolve([]);
  });
  expect(model.messages.filter(m => m.room_id === room.id)).toEqual([message, incoming]);
  expect(model.messages.filter(m => m.room_id === other.id)).toHaveLength(1);
  expect(model.roomRead.refreshing).toBe(false);
});

it("keeps the good timeline on failure and scopes stale indicators, retry and polling to the visible room", async () => {
  const read = vi.spyOn(api, "listRoomMessages").mockResolvedValueOnce([message])
    .mockRejectedValueOnce(new Error("offline")).mockResolvedValue([]);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => model.refreshAll());
  expect(model.messages).toEqual([message]);
  expect(model.failedReads).toContain("messages");
  await select(other.id);
  expect(model.failedReads).not.toContain("messages");
  await act(async () => model.navigate({ tab: "logs" }));
  await act(async () => model.refreshAll());
  expect(read).toHaveBeenCalledTimes(3);
  await select(room.id);
  await act(async () => connection.setOnline(false));
  expect(read.mock.calls[3][2]?.signal?.aborted).toBe(true);
  await act(async () => connection.setOnline(true));
  expect(read).toHaveBeenCalledTimes(5);
});

it("retires a stale poll before it can mark a fresh WS snapshot offline or release a newer refresh", async () => {
  const old = Promise.withResolvers<StatusResponse>();
  const current = Promise.withResolvers<StatusResponse>();
  const poll = vi.mocked(api.status).mockReturnValueOnce(old.promise)
    .mockResolvedValueOnce({ ...status, peers: [] }).mockReturnValueOnce(current.promise);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  await act(async () => { void model.refreshAll(); });
  await act(async () => push(snapshot));
  expect(poll.mock.calls[0][0]?.signal?.aborted).toBe(true);
  expect(model.health?.version).toBe("test");
  expect(model.uptimeSecs).toBe(status.uptime_secs);
  await act(async () => { void model.refreshAll(); });
  await act(async () => old.reject(new Error("late status")));
  expect(model.online).toBe(true);
  expect(model.peersError).toBeNull();
  expect(model.roomRead.refreshing).toBe(true);
  await act(async () => current.resolve({ ...status, peers: [] }));
  expect(model.roomRead.refreshing).toBe(false);
});

it("ends initial loading on a failed status and recovers on retry", async () => {
  vi.mocked(api.status).mockRejectedValueOnce(new Error("no connection"));
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  await act(async () => model.refreshAll());
  expect(model.roomRead).toMatchObject({ status: "error", refreshing: false });
  await act(async () => model.roomRead.retry());
  expect(model.roomRead).toMatchObject({ status: "ready", error: null });
  expect(model.selectedRoomId).toBe(room.id);
});

it("uses the latest selection in a batched snapshot and deletion and ignores a replay's older timestamp", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  await act(async () => {
    push(snapshot);
    model.navigate({ tab: "rooms", roomId: other.id });
    push(snapshot);
    push({ type: "message_created", payload: { ...message, created_at: 1 } });
  });
  expect(model.selectedRoomId).toBe(other.id);
  expect(model.rooms[0].updated_at).toBe(room.updated_at);
  await act(async () => {
    push({ type: "room_deleted", payload: { id: other.id } });
    push({ type: "room_deleted", payload: { id: room.id } });
  });
  expect(model.selectedRoomId).toBe("");
  expect(model.messages).toEqual([]);
  expect(model.rooms).toEqual([]);
});

it("does not lose confirmed room writes to an overlapping older list", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([message]);
  const list = Promise.withResolvers<typeof rooms>();
  vi.mocked(api.listRooms).mockReturnValueOnce(list.promise);
  vi.spyOn(api, "updateRoom").mockResolvedValue({ ...room, title: "changed" });
  vi.spyOn(api, "deleteRoom").mockResolvedValue({ id: other.id, deleted: true });
  await mount();
  await act(async () => push(snapshot));
  await act(async () => { void model.refreshAll(); });
  await act(async () => model.handleUpdateRoom(room.id, { title: "changed" }));
  await act(async () => model.handleDeleteRoom(other.id));
  await act(async () => list.resolve(rooms));
  expect(model.rooms).toEqual([{ ...room, title: "changed" }]);
  expect(model.selectedRoomId).toBe(room.id);
});

it("forwards cancellation through a late HTTP body and rejects a hit from outside the filter", async () => {
  const body = Promise.withResolvers<string>();
  const fetch = vi.fn().mockResolvedValueOnce({ ok: true, text: () => body.promise })
    .mockResolvedValueOnce(Response.json([{ message, snippet: message.content }]));
  vi.stubGlobal("fetch", fetch);
  const controller = new AbortController();
  const read = api.listRoomMessages(room.id, undefined, { signal: controller.signal });
  await Promise.resolve();
  expect(fetch.mock.calls[0][1].signal).toBe(controller.signal);
  controller.abort();
  body.resolve(JSON.stringify([message]));
  await expect(read).rejects.toMatchObject({ name: "AbortError" });
  await expect(api.searchMessages("review", other.id)).rejects.toThrow("different room");
});
