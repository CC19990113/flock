import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage } from "../../../../src/types";
import {
  createRoomStore, selectRoomItems, useRoomItems, type RoomStore,
} from "../../../../src/features/rooms/stream/view";
import { answer, first, second } from "./cases";

function rows(store: RoomStore, messages: ChatMessage[] = [], roomId = "A") {
  return selectRoomItems(roomId, messages, store.getSnapshot(roomId));
}

describe("R1 stream identity", () => {
  it("publishes the final with the original key even before the message list commits", () => {
    const store = createRoomStore(() => 100);
    const keys: string[][] = [];
    store.subscribe("A", () => keys.push(rows(store).map(item => item.key)));
    store.dispatch({ type: "stream_delta", payload: first });
    const [live] = rows(store);
    store.dispatch({ type: "stream_delta", payload: { ...first, kind: "text", delta: "partial" } });
    store.dispatch({ type: "message_created", payload: answer });
    expect(keys).toEqual([[live.key], [live.key], [live.key]]);
    expect(rows(store)).toEqual([{ kind: "message", key: live.key, message: answer, steps: live.steps }]);
    const committed = { ...answer, content: "committed" };
    expect(rows(store, [committed, committed])).toHaveLength(1);
    expect(rows(store, [committed])[0]).toMatchObject({ key: live.key, message: committed });
    store.acknowledge("A", [{ ...committed, room_id: "B" }]);
    expect(rows(store)[0].key).toBe(live.key);
    store.acknowledge("A", [committed]);
    expect(store.getSnapshot("A").pendingMessages).toHaveLength(0);
    store.reconcile("A", [committed]);
    store.dispatch({ type: "message_created", payload: answer });
    expect(rows(store, [committed])[0].key).toBe(live.key);
    expect(keys).toHaveLength(4);
  });

  it("retains two distinct keys when a parallel reply finishes first", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "stream_delta", payload: second });
    const [a, b] = rows(store);
    const other = { ...answer, id: "a2", reply_to: "q2", created_at: 110 };
    store.dispatch({ type: "message_created", payload: other });
    expect(rows(store)).toMatchObject([
      { kind: "message", key: b.key, message: other, steps: b.steps },
      { kind: "stream", key: a.key, steps: a.steps },
    ]);
    store.dispatch({ type: "message_created", payload: answer });
    expect(rows(store, [answer, other]).map(item => item.key)).toEqual([b.key, a.key]);
    expect(a.key).not.toBe(b.key);
  });

  it("assigns a new row to each anonymous, text-only turn even in the same millisecond", () => {
    const store = createRoomStore(() => 100);
    const delta = { ...first, kind: "text", message_id: null } as const;
    const final = { ...answer, reply_to: null };
    store.dispatch({ type: "stream_delta", payload: delta });
    const [initial] = rows(store);
    store.dispatch({ type: "message_created", payload: final });
    store.dispatch({ type: "stream_delta", payload: delta });
    store.dispatch({ type: "message_created", payload: final });
    const [settled, live] = rows(store);
    expect(settled.key).toBe(initial.key);
    expect(live.key).not.toBe(initial.key);
    store.dispatch({ type: "message_created", payload: { ...final, id: "next" } });
    expect(rows(store).map(item => item.key)).toEqual([initial.key, live.key]);
  });

  it("does not transfer a key for an ambiguous completion or a stale room snapshot", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "stream_delta", payload: second });
    const noReply = { ...answer, reply_to: null };
    store.dispatch({ type: "message_created", payload: noReply });
    expect(new Set(rows(store, [noReply]).map(item => item.key)).size).toBe(3);
    const matched = { ...answer, id: "__proto__" };
    store.dispatch({ type: "message_created", payload: matched });
    const elsewhere = { ...matched, room_id: "B" };
    const differentRoom = selectRoomItems("B", [matched, elsewhere], store.getSnapshot("A"));
    expect(differentRoom).toEqual(rows(store, [elsewhere], "B"));
    expect(differentRoom).toHaveLength(1);
    expect(differentRoom[0].key).not.toBe(rows(store, [matched])[0].key);
    expect(differentRoom[0].steps).toBeUndefined();
  });

  it("exposes the same keys through the React hook and pure projection", () => {
    const store = createRoomStore(() => 100);
    const messages = [{ ...answer, id: "past", created_at: 80 }];
    const rendered = vi.fn();
    function Probe() {
      const items = useRoomItems(store, "A", messages);
      rendered(items.map(item => item.key));
      return items.map(item => createElement("span", { key: item.key }, item.kind));
    }
    store.dispatch({ type: "stream_delta", payload: first });
    const keys = rows(store, messages).map(item => item.key);
    expect(renderToStaticMarkup(createElement(Probe))).toBe("<span>message</span><span>stream</span>");
    expect(rendered).toHaveBeenLastCalledWith(keys);
    store.dispatch({ type: "message_created", payload: answer });
    expect(renderToStaticMarkup(createElement(Probe))).toBe("<span>message</span><span>message</span>");
    expect(rendered).toHaveBeenLastCalledWith(keys);
  });
});

describe("R1 scoped subscriptions", () => {
  it("notifies only changed rooms and publishes a history batch once", () => {
    const store = createRoomStore(() => 100);
    const a = vi.fn();
    const b = vi.fn();
    store.subscribe("A", a);
    store.subscribe("B", b);
    const before = store.getSnapshot("B");
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "stream_delta", payload: second });
    const liveKeys = rows(store).map(item => item.key);
    const batch = [answer, { ...answer, id: "a2", reply_to: "q2" }];
    store.reconcile("A", batch);
    store.reconcile("A", batch);
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "message_created", payload: answer });
    store.expireBefore(100);
    expect(a).toHaveBeenCalledTimes(3);
    expect(rows(store).map(item => item.key)).toEqual(liveKeys);
    expect(store.getSnapshot("B")).toBe(before);
    expect(b).not.toHaveBeenCalled();
  });

  it("keeps accumulating while unmounted and detaches each registration independently", () => {
    const store = createRoomStore(() => 100);
    const listener = vi.fn();
    const off = store.subscribe("A", listener);
    const again = store.subscribe("A", listener);
    off();
    off();
    store.dispatch({ type: "stream_delta", payload: first });
    expect(listener).toHaveBeenCalledTimes(1);
    again();
    const [live] = rows(store);
    store.dispatch({ type: "stream_delta", payload: first });
    expect(rows(store)[0]).toMatchObject({ key: live.key, steps: [{ text: "firstfirst" }] });
    store.subscribe("A", listener);
    again();
    store.dispatch({ type: "message_created", payload: answer });
    expect(listener).toHaveBeenCalledTimes(2);
    expect(rows(store)[0].key).toBe(live.key);
  });

  it("invalidates expired rows and deleted rooms, and ignores events after scope disposal", () => {
    const store = createRoomStore(() => 100);
    const listener = vi.fn();
    store.subscribe("A", listener);
    store.dispatch({ type: "stream_delta", payload: first });
    const [original] = rows(store);
    store.expireBefore(101);
    expect(rows(store)).toEqual([]);
    store.dispatch({ type: "stream_delta", payload: first });
    expect(rows(store)[0].key).not.toBe(original.key);
    store.dispatch({ type: "room_deleted", payload: { id: "A" } });
    store.dispatch({ type: "room_deleted", payload: { id: "A" } });
    expect(rows(store)).toEqual([]);
    store.dispatch({ type: "stream_delta", payload: second });
    store.dispose();
    store.dispose();
    store.dispatch({ type: "stream_delta", payload: first });
    store.reconcile("A", [answer]);
    expect(rows(store)).toEqual([]);
    expect(listener).toHaveBeenCalledTimes(5);
  });
});

it("keeps the same order across partial commits with tied or invalid timestamps", () => {
  const store = createRoomStore(() => 100);
  store.dispatch({ type: "stream_delta", payload: first });
  store.dispatch({ type: "message_created", payload: answer });
  const later = { ...answer, id: "b" };
  const invalid = { ...answer, id: "c", created_at: NaN };
  const keys = (list: ChatMessage[]) => rows(store, list).map(row => row.key);
  expect(keys([later, invalid])).toEqual(keys([answer, later, invalid]));
});
