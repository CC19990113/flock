import { act, StrictMode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { useHubEvents } from "../../../src/app/useHubEvents";
import { getScopeId, resetScope, subscribeWs } from "../../../src/runtime/scope";
import * as backend from "../../../src/api";
import { createHost } from "../06/S2/mount";
import { room } from "../shared/data";

const snapshot = {
  type: "snapshot", payload: { rooms: [room], paused: false, peers: [], sessions: [], deliveries: [] },
};

async function connect(native = true, sleeping = false) {
  vi.useFakeTimers();
  const host = createHost();
  const sockets: Socket[] = [];
  class Socket {
    constructor() { sockets.push(this); }
    onmessage!: (frame: { data: string }) => void;
    onopen!: () => void;
    onclose!: () => void;
    close = vi.fn();
    frame(value: unknown) { this.onmessage({ data: JSON.stringify(value) }); }
  }
  vi.stubGlobal("WebSocket", Socket);
  vi.spyOn(backend, "isTauriEnv").mockReturnValue(native);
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
