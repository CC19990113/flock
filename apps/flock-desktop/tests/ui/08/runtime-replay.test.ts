import { afterEach, expect, it, vi } from "vitest";
import { createLegacyStreams } from "../../../src/runtime/legacyStreams";
import { createResourceStore, subscribeWs } from "../../../src/runtime";
import { decodeWsEvent } from "../../../src/runtime/decode";
import { getScopeId, publishWs, resetScope } from "../../../src/runtime/scope";
import { message, peer, room } from "../shared/data";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(next => { resolve = next; });
  return { promise, resolve };
}

afterEach(() => resetScope());

it("keeps the last good value through an HTTP 500 and rejects a late read after scope reset", async () => {
  const late = deferred<string[]>();
  const read = vi.fn()
    .mockResolvedValueOnce(["seed"])
    .mockRejectedValueOnce(new Error("HTTP 500 synthetic failure"))
    .mockReturnValueOnce(late.promise);
  const store = createResourceStore<string[]>(read);

  await store.refresh("rooms");
  expect(store.getSnapshot("rooms")).toMatchObject({ status: "ready", data: ["seed"] });

  await store.refresh("rooms");
  expect(store.getSnapshot("rooms")).toMatchObject({
    status: "error", data: ["seed"], error: new Error("HTTP 500 synthetic failure"),
  });

  const listener = vi.fn();
  store.subscribe("rooms", listener);
  const retired = store.refresh("rooms");
  await Promise.resolve();
  listener.mockClear();
  resetScope();
  late.resolve(["late data"]);
  await retired;
  expect(listener).not.toHaveBeenCalled();
  expect(read).toHaveBeenCalledTimes(3);
});

it("represents a confirmed empty result separately from loading and failure", async () => {
  const store = createResourceStore<string[]>(async () => []);
  const snapshot = store.getSnapshot("rooms");
  await snapshot.retry();
  expect(store.getSnapshot("rooms")).toMatchObject({
    status: "empty", data: [], refreshing: false, error: null,
  });
});

it("drops retired socket subscriptions and never dispatches malformed frames", () => {
  const listener = vi.fn();
  const scope = getScopeId();
  const detach = subscribeWs(listener);
  const valid = { type: "message_created", payload: message } as const;
  publishWs(scope, valid);
  expect(listener).toHaveBeenCalledTimes(1);

  resetScope();
  publishWs(scope, valid);
  expect(listener).toHaveBeenCalledTimes(1);
  detach();

  const validSnapshot = {
    type: "snapshot",
    payload: { paused: false, peers: [peer], sessions: [], rooms: [room], deliveries: [], goals: [] },
  } as const;
  expect(decodeWsEvent(validSnapshot)).toEqual(validSnapshot);
  for (const frame of [
    null,
    { type: "stream_delta", payload: { peer_id: "p", session_id: "s", delta: 1 } },
    { type: "message_created", payload: { ...message, attachments: {} } },
    { ...validSnapshot, payload: { ...validSnapshot.payload, rooms: [{}] } },
    { type: "snapshot", payload: { ...validSnapshot.payload, peers: null } },
  ]) expect(decodeWsEvent(frame)).toBeNull();
});

it("replays high-frequency stream deltas into one stable stream without cross-room leakage", () => {
  const streams = createLegacyStreams();
  const scope = getScopeId();
  const received = vi.fn((event: Parameters<typeof publishWs>[1]) => {
    if (event.type === "stream_delta") streams.append(event.payload);
  });
  const detach = subscribeWs(received);
  const rendered = vi.fn();
  const stop = streams.subscribe(rendered);

  for (let i = 0; i < 1_000; i++) {
    publishWs(scope, {
      type: "stream_delta",
      payload: { room_id: "room-a", peer_id: "observer", session_id: "session-a", delta: "x" },
    });
  }
  publishWs(scope, {
    type: "stream_delta",
    payload: { room_id: "room-b", peer_id: "observer", session_id: "session-b", delta: "other stream" },
  });

  expect(received).toHaveBeenCalledTimes(1_001);
  expect(Object.keys(streams.getSnapshot())).toEqual(["observer:session-a", "observer:session-b"]);
  expect(streams.getSnapshot()["observer:session-a"].text).toHaveLength(1_000);
  expect(streams.getSnapshot()["observer:session-b"].text).toBe("other stream");
  expect(rendered).toHaveBeenCalledTimes(1_001);
  stop();
  detach();
});
