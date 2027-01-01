import { act, StrictMode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import type { useHubEvents } from "../../../src/app/useHubEvents";
import { getScopeId, publishWs, resetScope } from "../../../src/runtime/scope";
import type { ChatMessage, Room, StatusResponse, WsUiEvent } from "../../../src/types";
import { createHost } from "../06/S2/mount";
import { federation, message, peer, room, status } from "../shared/data";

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
} satisfies WsUiEvent;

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

it("merges LAN pushes into an in-flight federation bootstrap without losing the rest of the status", async () => {
  const pending = Promise.withResolvers<typeof federation>();
  vi.mocked(api.getFederationStatus).mockReturnValueOnce(pending.promise);
  await mount();
  await act(async () => { void model.refreshFederation(); });
  const nodes: typeof federation.discovered_lan_nodes = [];
  await act(async () => {
    push({ type: "federation_lan_updated", payload: nodes });
    pending.resolve(federation);
  });
  expect(model.federationStatus?.config).toEqual(federation.config);
  expect(model.federationStatus?.discovered_lan_nodes).toBe(nodes);
  expect(model.failedReads).not.toContain("federation");
});

it("limits a stalled peer lookup to its own error, releases the poll, and recovers on retry", async () => {
  vi.useFakeTimers();
  vi.mocked(api.status).mockResolvedValue({ ...status, peers: [peer] });
  const pending = Promise.withResolvers<Awaited<ReturnType<typeof api.listPeerSessions>>>();
  const sessions = vi.spyOn(api, "listPeerSessions").mockReturnValueOnce(pending.promise).mockResolvedValue([]);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  const host = await mount();
  await act(async () => { void model.refreshAll(); });
  await act(async () => vi.advanceTimersByTimeAsync(30000));
  expect(model.online).toBe(true);
  expect(model.failedReads).toEqual(["sessions"]);
  expect(sessions.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await act(async () => model.refreshAll());
  await act(async () => pending.reject(new Error("old peer error")));
  expect(model.failedReads).toEqual([]);
  await host.render(null);
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps empty and ready accurate on live updates and rejects mismatched room acknowledgements", async () => {
  await mount();
  await act(async () => push({ type: "snapshot", payload: { ...snapshot.payload, rooms: [] } }));
  await act(async () => push({ type: "room_updated", payload: room }));
  expect(model.roomRead.status).toBe("ready");
  vi.spyOn(api, "updateRoom").mockResolvedValue(other);
  vi.spyOn(api, "deleteRoom").mockResolvedValue({ id: room.id, deleted: false });
  await act(async () => {
    await expect(model.handleUpdateRoom(room.id, { title: "rename" })).rejects.toThrow();
    await expect(model.handleDeleteRoom(room.id)).rejects.toThrow();
  });
  expect(model.rooms).toEqual([room]);
  await act(async () => push({ type: "room_deleted", payload: { id: room.id } }));
  expect(model.roomRead.status).toBe("empty");
});

it("lets a hung history request time out, retry and ignore a late successful response", async () => {
  vi.useFakeTimers();
  const stalled = Promise.withResolvers<ChatMessage[]>();
  const read = vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(stalled.promise).mockResolvedValue([message]);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => vi.advanceTimersByTimeAsync(30000));
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  expect(model.messageReads.getSnapshot(room.id)).toMatchObject({ status: "error", refreshing: false });
  await act(async () => model.messageReads.getSnapshot(room.id).retry());
  await act(async () => stalled.resolve([]));
  expect(model.messages).toEqual([message]);
  expect(model.failedReads).not.toContain("messages");
});

it("allows a second poll after a hung first status request without waiting for a socket event", async () => {
  vi.useFakeTimers();
  const stalled = Promise.withResolvers<StatusResponse>();
  vi.mocked(api.status).mockReturnValueOnce(stalled.promise);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  await act(async () => { void model.refreshAll(); });
  await act(async () => vi.advanceTimersByTimeAsync(30000));
  expect(model.roomRead.status).toBe("error");
  await act(async () => model.refreshAll());
  await act(async () => stalled.reject(new Error("too late")));
  expect(model.online).toBe(true);
  expect(model.roomRead.status).toBe("ready");
  expect(model.peersError).toBeNull();
});

it("finishes bootstrap and merges per-room changes made before the first HTTP list arrives", async () => {
  const list = Promise.withResolvers<Room[]>();
  vi.mocked(api.listRooms).mockReturnValueOnce(list.promise);
  const incoming = { ...message, created_at: room.updated_at + 5 };
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([incoming]);
  await mount();
  await act(async () => { void model.refreshAll(); });
  const edited = { ...other, title: "live title" };
  const untouched = { ...room, id: "untouched" };
  await act(async () => {
    push({ type: "message_created", payload: incoming });
    push({ type: "room_updated", payload: edited });
    push({ type: "room_deleted", payload: { id: "gone" } });
    list.resolve([room, other, { ...room, id: "gone" }, untouched]);
  });
  expect(model.roomRead).toMatchObject({ status: "ready", refreshing: false });
  expect(model.rooms).toEqual([{ ...room, updated_at: incoming.created_at }, edited, untouched]);
  expect(model.selectedRoomId).toBe(room.id);
});

it("retires a visit even when React batches both navigations into one render", async () => {
  const delayed = Promise.withResolvers<ChatMessage[]>();
  const read = vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(delayed.promise)
    .mockResolvedValueOnce([message]);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => {
    model.navigate({ tab: "rooms", roomId: other.id });
    model.navigate({ tab: "rooms", roomId: room.id });
    delayed.resolve([{ ...message, content: "old visit" }]);
  });
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  expect(read.mock.calls.map(([id]) => id)).toEqual([room.id, room.id]);
  expect(model.messages).toEqual([message]);
});

it.each(["WS", "HTTP"])("purges missed room deletions and deep links on the next %s list", async source => {
  vi.spyOn(api, "listRoomMessages").mockImplementation(async id => id === room.id ? [message] : []);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => {
    model.navigate({ tab: "rooms", roomId: room.id, messageId: message.id });
    const session = { room_id: room.id, peer_id: "peer", session_id: "session" };
    push({ type: "stream_delta", payload: { ...session, delta: "live" } });
    push({ type: "approval_blocked", payload: { ...session, reason: "pending" } });
  });
  expect(model.messages).toEqual([message]);
  expect(model.approvalAlerts).toHaveLength(1);
  expect(Object.values(model.roomStore.getSnapshot(room.id).liveStreams)).toHaveLength(1);
  if (source === "WS") {
    await act(async () => push({ type: "snapshot", payload: { ...snapshot.payload, rooms: [other] } }));
  } else {
    vi.mocked(api.listRooms).mockResolvedValueOnce([other]);
    await act(async () => model.refreshAll());
  }
  expect(model.selectedRoomId).toBe(other.id);
  expect(model.desktop.route).toEqual({ tab: "rooms", roomId: other.id });
  expect(model.messages).toEqual([]);
  expect(model.approvalAlerts).toEqual([]);
  expect(model.roomStore.getSnapshot(room.id).liveStreams).toEqual({});
});

it("does not let an unavailable federation read block room bootstrap and later health polls", async () => {
  const stalled = Promise.withResolvers<typeof federation>();
  vi.mocked(api.getFederationStatus).mockReturnValueOnce(stalled.promise);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  await act(async () => { void model.refreshAll(); });
  expect(model.roomRead.status).toBe("ready");
  await act(async () => model.refreshAll());
  await act(async () => stalled.reject(new Error("stale federation error")));
  expect(api.status).toHaveBeenCalledTimes(2);
  expect(model.failedReads).not.toContain("federation");
  expect(model.federationStatus).toEqual(federation);
});

it("releases callers on snapshot retirement even if the HTTP transport ignores cancellation", async () => {
  const stalled = Promise.withResolvers<Room[]>();
  vi.mocked(api.listRooms).mockReturnValueOnce(stalled.promise);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  await mount();
  const settled = vi.fn();
  await act(async () => { void model.refreshAll().then(settled); });
  await act(async () => push(snapshot));
  expect(settled).toHaveBeenCalledOnce();
  await act(async () => stalled.resolve([]));
  expect(model.rooms).toEqual(rooms);
});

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

it("retains a confirmed summary over an overlapping older room list", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  const stale = Promise.withResolvers<Room[]>();
  vi.mocked(api.listRooms).mockReturnValueOnce(stale.promise);
  const saved = { ...room, summary: { content: "Confirmed result", revision: "v1", updated_by: "human", updated_at: 1000 } };
  const publish = vi.spyOn(api, "publishRoomSummary").mockResolvedValue(saved);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => { void model.refreshAll(); });
  await act(async () => model.handlePublishRoomSummary(room.id, { content: "Confirmed result" }));
  await act(async () => stale.resolve(rooms));
  expect(publish).toHaveBeenCalledWith(room.id, { content: "Confirmed result" });
  expect(model.rooms.find(current => current.id === room.id)).toEqual(saved);
});

it("does not select the old room when its summary save finishes late", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  const pending = Promise.withResolvers<Room>();
  vi.spyOn(api, "publishRoomSummary").mockReturnValue(pending.promise);
  await mount();
  await act(async () => push(snapshot));
  let save!: Promise<void>;
  await act(async () => { save = model.handlePublishRoomSummary(room.id, { content: "Result from A" }); });
  await select(other.id);
  const saved = { ...room, summary: { content: "Result from A", revision: "v1", updated_by: "human", updated_at: 1000 } };
  vi.mocked(api.listRooms).mockResolvedValue([saved, other]);
  await act(async () => { pending.resolve(saved); await save; });
  expect(model.selectedRoomId).toBe(other.id);
  expect(model.rooms.find(current => current.id === room.id)).toEqual(saved);
  expect(model.rooms.find(current => current.id === other.id)?.summary).toBeUndefined();
});

it("rejects an unconfirmed summary response without changing either room", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  vi.spyOn(api, "publishRoomSummary").mockResolvedValue(other);
  await mount();
  await act(async () => push(snapshot));
  await act(async () => {
    await expect(model.handlePublishRoomSummary(room.id, { content: "Result" })).rejects.toThrow("not confirmed");
  });
  expect(model.rooms).toEqual(rooms);
});

it("ignores a summary response after its controller scope is retired", async () => {
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  const pending = Promise.withResolvers<Room>();
  vi.spyOn(api, "publishRoomSummary").mockReturnValue(pending.promise);
  await mount();
  await act(async () => push(snapshot));
  let save!: Promise<void>;
  await act(async () => { save = model.handlePublishRoomSummary(room.id, { content: "Retired result" }); });
  const reads = vi.mocked(api.listRooms).mock.calls.length;
  resetScope();
  await act(async () => { pending.resolve(room); await save; });
  expect(api.listRooms).toHaveBeenCalledTimes(reads);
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
