import { act, StrictMode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { useHubEvents } from "../../../src/app/useHubEvents";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import type { ChatMessage, StatusResponse } from "../../../src/types";
import { getScopeId, resetScope, subscribeWs } from "../../../src/runtime/scope";
import * as backend from "../../../src/api";
import { createHost } from "../06/S2/mount";
import { federation, message, room, status } from "../shared/data";

vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/PreferencesContext", () => ({ usePreferences: () => ({ t: {} }) }));

const snapshot = {
  type: "snapshot", payload: { rooms: [room], paused: false, peers: [], sessions: [], deliveries: [] },
};

function socketHost(native: boolean) {
  vi.useFakeTimers();
  const host = createHost();
  const sockets: Socket[] = [];
  class Socket {
    constructor() { sockets.push(this); }
    onmessage!: (frame: { data: string }) => void;
    onopen!: () => void;
    onclose!: () => void;
    onerror!: () => void;
    close = vi.fn();
    frame(value: unknown) { this.onmessage({ data: JSON.stringify(value) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  vi.spyOn(backend, "isTauriEnv").mockReturnValue(native);
  return { host, sockets };
}

async function connect(native = true, sleeping = false) {
  const { host, sockets } = socketHost(native);
  const receive = vi.fn();
  const observe = vi.fn();
  subscribeWs(observe);
  const refreshAll = vi.fn(async () => {});
  const options = {
    scopeId: getScopeId(), sleeping, retireReads: vi.fn(), receive, refreshAll, setOnline: vi.fn(),
    setReconnecting: vi.fn(), setAuthSyncing: vi.fn(), setWebUnlockReady: vi.fn(),
  };
  function Screen() {
    useHubEvents(options);
    return null;
  }
  await host.render(<StrictMode><Screen /></StrictMode>);
  expect(sockets).toHaveLength(native ? 1 : 0);
  return { host, sockets, receive, observe, refreshAll, options };
}

afterEach(() => resetScope());

it("recovers the mounted controller and stream store when bootstrap and old history finish after reconnect", async () => {
  const { host, sockets } = socketHost(true);
  const { api } = backend;
  const bootstrap = Promise.withResolvers<StatusResponse>();
  const old = Promise.withResolvers<ChatMessage[]>();
  const final = { ...message, from_session: "work", reply_to: "req" };
  vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
  vi.spyOn(api, "status").mockReturnValueOnce(bootstrap.promise).mockResolvedValue({ ...status, peers: [] });
  vi.spyOn(api, "listRooms").mockResolvedValue([room]);
  vi.spyOn(api, "listDeliveries").mockResolvedValue([]);
  vi.spyOn(api, "listGoals").mockResolvedValue([]);
  vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  const read = vi.spyOn(api, "listRoomMessages").mockReturnValue(old.promise);
  let model!: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return null;
  }
  await host.render(<StrictMode><Screen /></StrictMode>);
  const [first] = sockets;
  await act(async () => first.onopen());
  await act(async () => first.frame({ ...snapshot, seq: 10 }));
  const pid = model.health?.pid;
  const late = first.onmessage;
  const delta = {
    type: "stream_delta", payload: {
      peer_id: message.from_peer, session_id: "work", room_id: room.id, message_id: "req", delta: "initial",
    },
  };
  await act(async () => first.frame({ ...delta, seq: 11 }));
  expect(Object.values(model.roomStore.getSnapshot(room.id).liveStreams)).toHaveLength(1);
  await act(async () => first.frame({ ...delta, seq: 13 }));
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  const second = sockets[1];
  await act(async () => second.onopen());
  read.mockResolvedValue([final]);
  await act(async () => second.frame({ ...snapshot, seq: 2 }));
  await act(async () => {
    late({ data: JSON.stringify({ ...delta, seq: 12 }) });
    late({ data: JSON.stringify({ type: "room_deleted", payload: { id: room.id } }) });
    old.resolve([{ ...final, content: "obsolete" }]);
    bootstrap.reject(new Error("late status"));
  });
  expect(model.online).toBe(true);
  expect(model.reconnecting).toBe(false);
  expect(model.selectedRoomId).toBe(room.id);
  expect(model.messages).toEqual([final]);
  expect(model.roomStore.getSnapshot(room.id).liveStreams).toEqual({});
  await host.render(null);
  expect(vi.getTimerCount()).toBe(0);
  expect(pid).toBe(1);
});

it("requires a fresh baseline after a normal disconnect from a snapshot-capable hub", async () => {
  const { sockets, receive, observe } = await connect();
  const [first] = sockets;
  first.onopen();
  first.frame({ ...snapshot, seq: 8 });
  const lateClose = first.onclose;
  first.onerror();
  lateClose();
  await vi.advanceTimersByTimeAsync(1000);
  expect(sockets).toHaveLength(2);
  const second = sockets[1];
  second.onopen();
  second.frame({ type: "room_deleted", seq: 9, payload: { id: room.id } });
  expect(receive).toHaveBeenCalledOnce();
  expect(observe).toHaveBeenCalledOnce();
  second.frame({ ...snapshot, seq: 0 });
  second.frame({ type: "room_updated", seq: 1, payload: room });
  expect(receive.mock.calls.map(([event]) => event.type)).toEqual(["snapshot", "snapshot", "room_updated"]);
});

it("never dispatches an invalid sequence as an unsequenced mutation", async () => {
  const { sockets, receive, observe } = await connect();
  sockets[0].frame({ ...snapshot, seq: 12 });
  for (const seq of [-1, 12.5, Number.MAX_SAFE_INTEGER + 1, "11"]) {
    sockets[0].frame({ type: "room_deleted", seq, payload: { id: room.id } });
  }
  expect(receive).toHaveBeenCalledTimes(1);
  expect(observe).toHaveBeenCalledTimes(1);
});

it("expires a recovery connection that opens but never supplies a valid snapshot", async () => {
  const { host, sockets } = await connect();
  sockets[0].frame({ type: "lagged" });
  await vi.advanceTimersByTimeAsync(1000);
  sockets[1].onopen();
  sockets[1].frame({ type: "snapshot", payload: { rooms: [] } });
  await vi.advanceTimersByTimeAsync(30000);
  expect(sockets[1].close).toHaveBeenCalledOnce();
  await host.render(null);
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps only a single socket in StrictMode and drops callbacks captured before unmount", async () => {
  const { host, sockets, receive, observe } = await connect();
  const [socket] = sockets;
  socket.frame(snapshot);
  expect(receive).toHaveBeenCalledTimes(1);
  expect(observe).toHaveBeenCalledTimes(1);
  const lateMessage = socket.onmessage;
  const lateClose = socket.onclose;
  await host.render(null);
  lateMessage({ data: JSON.stringify(snapshot) });
  lateClose();
  await act(async () => vi.advanceTimersByTimeAsync(60000));
  expect(sockets).toHaveLength(1);
  expect(socket.close).toHaveBeenCalledTimes(1);
  expect(receive).toHaveBeenCalledTimes(1);
  expect(observe).toHaveBeenCalledTimes(1);
});

it.each([{ type: "lagged" }, { type: "Lagged" }, { type: "room_updated", seq: 12, payload: room }])(
  "retires the socket on lost history %# before any more deltas are published", async gap => {
    const { sockets, receive, observe, options, refreshAll } = await connect();
    const [socket] = sockets;
    socket.frame({ ...snapshot, seq: 10 });
    const late = socket.onmessage;
    socket.frame(gap);
    late({ data: JSON.stringify({ type: "room_deleted", payload: { id: room.id }, seq: 13 }) });
    expect(socket.close).toHaveBeenCalledTimes(1);
    expect(options.retireReads).toHaveBeenCalledTimes(1);
    expect(refreshAll).toHaveBeenCalledTimes(2);
    expect(refreshAll).toHaveBeenLastCalledWith({ includeSessions: true, passive: true });
    await vi.advanceTimersByTimeAsync(1000);
    expect(sockets).toHaveLength(2);
    const fresh = sockets[1];
    fresh.onopen();
    fresh.frame({ type: "room_deleted", seq: 14, payload: { id: room.id } });
    expect(receive).toHaveBeenCalledTimes(1);
    expect(observe).toHaveBeenCalledTimes(1);
    fresh.frame({ ...snapshot, sequence: 20 });
    fresh.frame({ type: "room_deleted", sequence: 19, payload: { id: room.id } });
    fresh.frame({ type: "room_updated", sequence: 21, payload: room });
    fresh.frame({ type: "room_updated", sequence: 21, payload: room });
    late({ data: JSON.stringify({ ...snapshot, seq: 22 }) });
    expect(observe).toHaveBeenCalledTimes(3);
    expect(receive.mock.calls.map(([event]) => event.type)).toEqual(["snapshot", "snapshot", "room_updated"]);
  },
);

it("backs off once per failed socket, resets after a good frame and cancels retries on scope retirement", async () => {
  const { sockets, receive } = await connect();
  for (const delay of [1000, 1500, 2250, 3375, 5000, 5000]) {
    const count = sockets.length;
    const socket = sockets[count - 1];
    const close = socket.onclose;
    const open = socket.onopen;
    const send = socket.onmessage;
    close();
    close();
    open();
    send({ data: JSON.stringify(snapshot) });
    await vi.advanceTimersByTimeAsync(delay - 1);
    expect(sockets).toHaveLength(count);
    await vi.advanceTimersByTimeAsync(1);
    expect(sockets).toHaveLength(count + 1);
  }
  expect(receive).not.toHaveBeenCalled();
  sockets.at(-1)!.frame(snapshot);
  sockets.at(-1)!.onclose();
  await vi.advanceTimersByTimeAsync(1000);
  expect(sockets).toHaveLength(8);
  sockets.at(-1)!.onclose();
  resetScope();
  await vi.advanceTimersByTimeAsync(120000);
  expect(sockets).toHaveLength(8);
  expect(vi.getTimerCount()).toBe(0);
});

it("does not start a socket or poll on the locked web screen", async () => {
  const { options, refreshAll } = await connect(false);
  expect(options.setWebUnlockReady).toHaveBeenCalledWith(true);
  expect(refreshAll).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});

it("ignores invalid frames, permits unsequenced events and suppresses idle polling while asleep", async () => {
  const { sockets, receive, refreshAll } = await connect(true, true);
  const [socket] = sockets;
  socket.onopen();
  socket.onmessage({ data: "broken" });
  socket.frame({ type: "snapshot", payload: {} });
  socket.frame({ type: "room_updated", payload: room });
  socket.frame({ type: "room_deleted", payload: { id: room.id } });
  await vi.advanceTimersByTimeAsync(65000);
  expect(receive).toHaveBeenCalledTimes(2);
  expect(refreshAll).toHaveBeenCalledTimes(2);
  expect(sockets).toHaveLength(1);
});
