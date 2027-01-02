import { act, StrictMode } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import * as backend from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import type { useHubEvents } from "../../../src/app/useHubEvents";
import { getScopeId, publishWs, resetScope } from "../../../src/runtime/scope";
import type { ChatMessage, DeliveryRecord, Room, StatusResponse, WsUiEvent } from "../../../src/types";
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

it("T15 keeps independent history anchors and aborts both directions on a channel switch", async () => {
  const page = (rows: ChatMessage[], has_more = false) => Object.assign([...rows], { has_more });
  const main = Array.from({ length: 501 }, (_, i) => ({ ...message, id: "main-" + i }));
  const topic = { ...message, id: "topic-1", channel_id: "topic" };
  const before = Promise.withResolvers<ChatMessage[]>();
  const after = Promise.withResolvers<ChatMessage[]>();
  const read = vi.spyOn(api, "listRoomMessages").mockResolvedValueOnce(page(main.slice(-100), true))
    .mockReturnValueOnce(before.promise).mockReturnValueOnce(after.promise)
    .mockResolvedValueOnce(page([topic])).mockResolvedValueOnce(page([]))
    .mockResolvedValueOnce(page(main.slice(0, -100))).mockResolvedValueOnce(page([]));
  await mount();
  await act(async () => push(snapshot));
  await act(async () => { void model.roomHistory?.loadOlder(); });
  await act(async () => model.refreshAll());
  expect(read.mock.calls[1][2]).toMatchObject({ channel_id: "main", before_message_id: "main-401" });
  expect(read.mock.calls[2][2]).toMatchObject({ channel_id: "main", after_message_id: "main-500" });
  await act(async () => model.selectRoomChannel(room.id, "draft:pending"));
  for (const index of [1, 2]) expect(read.mock.calls[index][2]?.signal?.aborted).toBe(true);
  expect(read).toHaveBeenCalledTimes(3);
  expect(model.roomHistory).toBeUndefined();
  await act(async () => {
    model.selectRoomChannel(room.id, "topic");
    before.resolve(page([{ ...message, id: "stale-before" }]));
    after.resolve(page([{ ...message, id: "stale-after" }]));
  });
  expect(read.mock.calls[3][2]).toMatchObject({ channel_id: "topic", after_message_id: undefined });
  expect(model.roomHistory).toMatchObject({ first: topic.id, last: topic.id, hasOlder: false });
  await act(async () => model.selectRoomChannel(room.id, "main"));
  expect(read.mock.calls[4][2]).toMatchObject({ channel_id: "main", after_message_id: "main-500" });
  await act(async () => { await model.roomHistory?.loadOlder(); });
  expect(read.mock.calls[5][2]).toMatchObject({ channel_id: "main", before_message_id: "main-401" });
  expect(model.messages.filter(row => !row.channel_id)).toEqual(main);
  await act(async () => model.selectRoomChannel(room.id, "topic"));
  expect(read.mock.calls[6][2]).toMatchObject({ channel_id: "topic", after_message_id: topic.id });
  expect(model.messages.filter(row => row.channel_id === "topic")).toEqual([topic]);
});

it("T13 preserves the real request, embedded receipts and stop across a delayed history read", async () => {
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  const delivery: DeliveryRecord = {
    id: "receipt", message_id: message.id, room_id: room.id, from_peer: "human",
    target_peer: peer.id, target_session: "C2", session_strategy: { kind: "auto" },
    attempts: 1, created_at: 1, updated_at: 1, status: "queued",
  };
  const cancelled = { ...delivery, status: "cancelled" as const, updated_at: 2 };
  const request = { ...message, request_id: "req", request_stopped: false, from_peer: "human", deliveries: [delivery] };
  const independent = { ...request, id: "independent", request_id: "other", reply_to: request.id, deliveries: [] };
  const delayed = Promise.withResolvers<ChatMessage[]>();
  vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(delayed.promise).mockResolvedValue([]);
  vi.spyOn(api, "stopRequest").mockResolvedValue({ request_id: "req", stopped: true, deliveries: [cancelled] });
  await mount();
  await act(async () => push(snapshot));
  await act(async () => {
    push({ type: "message_created", payload: request });
    push({ type: "message_created", payload: independent });
  });
  expect(model.roomDeliveries).toEqual([delivery]);
  expect(model.deliveries).toEqual([]);
  model.interactionFor(room.id).enable(true);
  await act(async () => { await model.handleStopRequest(room.id, "req"); });
  await act(async () => delayed.resolve([request]));
  expect(model.messages.find(row => row.id === message.id)).toMatchObject({ request_id: "req", request_stopped: true });
  expect(model.messages.find(row => row.id === independent.id)?.request_stopped).toBe(false);
  expect(model.roomDeliveries).toEqual([cancelled]);
  expect(model.interactionFor(room.id).getSnapshot().paused).toBeUndefined();
});

it("T14 routes one confirmed draft and leaves newer input and channel selection untouched after a late ACK", async () => {
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  const sent = Promise.withResolvers<Awaited<ReturnType<typeof api.sendHumanMessage>>>();
  const write = vi.spyOn(api, "sendHumanMessage").mockReturnValueOnce(sent.promise);
  await mount();
  await act(async () => push(snapshot));
  const interaction = model.interactionFor(room.id);
  interaction.enable(true);
  const main = interaction.forChannel("main");
  main.edit({ content: "keep main", reply_to: "main-message" });
  const topic = interaction.forChannel("draft", ["a", "b"], true);
  topic.edit({ content: "review", attachments: [{ name: "notes" }],
    routes: [{ peer_id: "a", session_strategy: { kind: "existing", session_id: "C2" }, model: "custom" }] });
  const draft = topic.getSnapshot().draft;
  const payload = { ...draft, channel_peers: ["a", "b"], preview_fingerprint: "plan" };
  const submit = () => model.handleSendHumanMessage(room.id, payload, "[]", new AbortController().signal);
  let sending!: Promise<void>;
  await act(async () => {
    model.selectRoomChannel(room.id, "draft:pending");
    sending = topic.send(draft, submit);
    await topic.send(draft, submit);
  });
  expect(write).toHaveBeenCalledExactlyOnceWith(room.id, payload);
  topic.edit({ content: "new edit", reply_to: "topic-message" });
  await act(async () => model.selectRoomChannel(room.id, "main"));
  await act(async () => {
    sent.resolve({ room_id: room.id, channel_id: "assigned", message_id: "sent", deliveries: [] });
    await sending;
  });
  const promoted = interaction.forChannel("assigned", ["b", "a"]);
  expect(promoted.getSnapshot().draft).toMatchObject({
    content: "new edit", reply_to: "topic-message", attachments: draft.attachments, routes: draft.routes,
  });
  expect(main.getSnapshot().draft).toMatchObject({ content: "keep main", reply_to: "main-message" });
  expect(model.roomHistory?.channelId).toBe("main");
});

it("keeps node identities across WS-first bootstrap, peer updates and status refreshes", async () => {
  const remote = { ...peer, remote_node_id: "node-B", endpoint: {
    kind: "remote" as const, url: "", remote_hub_id: "hub-7", remote_peer_id: "alice",
  } };
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  vi.mocked(api.status).mockResolvedValue({ ...status, local_node_id: "node-A", peers: [remote] });
  await mount();
  await act(async () => push({ ...snapshot, payload: { ...snapshot.payload, peers: [remote] } }));
  expect(model.localNodeId).toBe("node-A");
  expect(model.peers[0].remote_node_id).toBe("node-B");
  await act(async () => push({ type: "peer_updated", payload: { ...remote, remote_node_id: "node-C" } }));
  expect(model.peers[0].remote_node_id).toBe("node-C");
  vi.mocked(api.status).mockResolvedValue({ ...status, local_node_id: "node-D", peers: [remote] });
  await act(async () => model.refreshAll());
  expect(model.localNodeId).toBe("node-D");
  expect(model.peers[0].remote_node_id).toBe("node-B");
});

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
