import { describe, expect, it } from "vitest";
import { createRoomStore } from "../../../../src/features/rooms/stream/model";
import { answer, cases, first, second } from "./cases";

describe("R1 room stream matching", () => {
  it.each(cases)("$name", ({ events, live, records }) => {
    const store = createRoomStore(() => 100);
    for (const event of events) store.dispatch(event);
    for (const [roomId, expected] of Object.entries(live)) {
      const { liveStreams, recentWorkRecords } = store.getSnapshot(roomId);
      expect(Object.values(liveStreams).map(stream => stream.steps[0]?.text)).toEqual(expected);
      expect(Object.keys(recentWorkRecords).sort()).toEqual(Object.keys(records[roomId]).sort());
      for (const [id, text] of Object.entries(records[roomId])) {
        expect(recentWorkRecords[id][0].text).toBe(text);
      }
    }
  });

  it("ignores a completion without a room field without consuming its ID", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: first });
    const before = store.getSnapshot("A");
    const incomplete = { ...answer };
    Reflect.deleteProperty(incomplete, "room_id");
    store.dispatch({ type: "message_created", payload: incomplete });
    expect(store.getSnapshot("A")).toBe(before);
    store.dispatch({ type: "message_created", payload: answer });
    expect(store.getSnapshot("A").recentWorkRecords.a1[0].text).toBe("first");
  });

  it("keeps tuple boundaries even when an identifier contains the delimiter", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: { ...first, peer_id: "a:b", session_id: "c" } });
    store.dispatch({ type: "stream_delta", payload: { ...first, peer_id: "a", session_id: "b:c" } });
    expect(Object.keys(store.getSnapshot("A").liveStreams)).toHaveLength(2);
  });

  it("handles unrelated WS events and reconnect snapshots without guessing a room", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: first });
    const before = store.getSnapshot("A");
    const session = { peer_id: "agent", session_id: "session", run_state: "idle", updated_at: 101 } as const;
    store.dispatch({ type: "session_updated", payload: session });
    store.dispatch({ type: "sessions_batch", payload: { peer_id: "agent", sessions: [session] } });
    store.dispatch({ type: "snapshot", payload: {
      paused: false, peers: [], sessions: [session], rooms: [], deliveries: [],
    } });
    store.dispatch({ type: "stream_delta", payload: { ...first, room_id: "B" } });
    expect(store.getSnapshot("A")).toBe(before);
    store.dispatch({ type: "message_created", payload: answer });
    expect(store.getSnapshot("A").recentWorkRecords.a1[0].text).toBe("first");
  });

  it("only reconciles explicit replies in the requested room, even across replay", () => {
    const store = createRoomStore(() => 100);
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "stream_delta", payload: second });
    store.dispatch({ type: "stream_delta", payload: { ...first, room_id: "B" } });
    const other = store.getSnapshot("B");
    const old = { ...answer, id: "old", reply_to: null };
    const batch = [answer, { ...answer, room_id: "B" }, old];
    store.reconcile("A", batch);
    const current = store.getSnapshot("A");
    expect(Object.values(current.liveStreams).map(s => s.message_id)).toEqual(["q2"]);
    expect(Object.keys(current.recentWorkRecords)).toEqual(["a1"]);
    store.reconcile("A", batch);
    store.dispatch({ type: "message_created", payload: old });
    expect(store.getSnapshot("A")).toBe(current);
    expect(store.getSnapshot("B")).toBe(other);
  });

  it("keeps prior snapshots unchanged and preserves raw steps for record normalization", () => {
    let time = 100;
    const store = createRoomStore(() => time);
    const send = (payload: typeof first) => store.dispatch({ type: "stream_delta", payload });
    send(first);
    const before = store.getSnapshot("A");
    const [original] = Object.values(before.liveStreams);
    time++;
    send({ ...first, delta: " part" });
    send({ ...first, kind: "tool_call", delta: "", call_id: "t", tool_name: "check", tool_input: "{" });
    send({ ...first, kind: "tool_call", delta: "", call_id: "t", tool_input: "}" });
    send({ ...first, kind: "tool_result", delta: "", call_id: "t", tool_output: "ok", is_error: false });
    send({ ...first, kind: "text", delta: "body" });
    send({ ...first, kind: undefined, delta: "!" });
    const stream = store.getSnapshot("A").liveStreams[original.key];
    expect(stream.text).toBe("body!");
    expect(stream.updated_at).toBe(101);
    expect(original.steps).toEqual([{ kind: "thinking", seq: 1, text: "first", time: 100 }]);
    store.dispatch({ type: "message_created", payload: answer });
    expect(store.getSnapshot("A").recentWorkRecords.a1).toMatchObject([
      { kind: "thinking", seq: 1, text: "first part" },
      { kind: "tool_call", seq: 2, call_id: "t", tool_name: "check", tool_input: "{}" },
      { kind: "tool_result", seq: 3, call_id: "t", tool_output: "ok", is_error: false },
    ]);
    expect(Object.keys(store.getSnapshot("A").liveStreams)).toHaveLength(0);
  });

  it("expires only inactive streams before the caller-supplied cutoff and releases deleted rooms", () => {
    let time = 100;
    const store = createRoomStore(() => time);
    store.dispatch({ type: "stream_delta", payload: first });
    store.dispatch({ type: "stream_delta", payload: second });
    time = 150;
    store.dispatch({ type: "stream_delta", payload: { ...second, kind: "text", delta: "more" } });
    store.dispatch({ type: "stream_delta", payload: { ...first, room_id: "B" } });
    const other = store.getSnapshot("B");
    store.expireBefore(150);
    expect(Object.values(store.getSnapshot("A").liveStreams).map(s => s.message_id)).toEqual(["q2"]);
    store.dispatch({ type: "room_deleted", payload: { id: "A" } });
    expect(store.getSnapshot("A").liveStreams).toEqual({});
    expect(store.getSnapshot("B")).toBe(other);
  });

  it("does not share stream or completion state across store instances", () => {
    const firstScope = createRoomStore(() => 100);
    const secondScope = createRoomStore(() => 100);
    firstScope.dispatch({ type: "message_created", payload: answer });
    secondScope.dispatch({ type: "stream_delta", payload: first });
    secondScope.dispatch({ type: "message_created", payload: answer });
    expect(secondScope.getSnapshot("A").recentWorkRecords.a1[0].text).toBe("first");
    expect(firstScope.getSnapshot("A").recentWorkRecords).toEqual({});
  });
});

it("ignores broken identities before deduplication and normalizes the stream tuple", () => {
  const store = createRoomStore(() => 100);
  for (const field of ["session_id", "peer_id"]) {
    store.dispatch({ type: "stream_delta", payload: { ...first, [field]: null } });
  }
  store.dispatch({ type: "stream_delta", payload: { ...first, session_id: " session " } });
  for (const field of ["id", "from_peer", "from_session", "reply_to"]) {
    store.dispatch({ type: "message_created", payload: { ...answer, [field]: 42 } });
  }
  expect(store.getSnapshot("A").pendingMessages).toHaveLength(0);
  store.dispatch({ type: "message_created", payload: answer });
  expect(store.getSnapshot("A").recentWorkRecords.a1[0].text).toBe("first");
});

it("keeps two channels separate on one live session and ignores a conflicting completion", () => {
  const store = createRoomStore(() => 100);
  const live = () => Object.values(store.getSnapshot("A").liveStreams);
  for (const channel_id of ["main", "review"]) {
    store.dispatch({ type: "stream_delta", payload: { ...first, channel_id, message_id: null, delta: channel_id } });
  }
  expect(live().map(row => row.channel_id)).toEqual(["main", "review"]);
  store.dispatch({ type: "message_created", payload: { ...answer, channel_id: "review", reply_to: null } });
  expect(live().map(row => row.channel_id)).toEqual(["main"]);
  store.dispatch({ type: "stream_delta", payload: { ...second, channel_id: "review" } });
  const final = { ...answer, id: "a2", reply_to: second.message_id };
  store.dispatch({ type: "message_created", payload: { ...final, channel_id: "main" } });
  expect(live().map(row => row.channel_id)).toEqual(["main", "review"]);
  store.dispatch({ type: "message_created", payload: { ...final, channel_id: "review" } });
  expect(live().map(row => row.channel_id)).toEqual(["main"]);
  expect(store.getSnapshot("A").recentWorkRecords.a2[0].text).toBe("second");
});

it("upgrades an unresolved history row only on a new explicit reply for the same sender", () => {
  const store = createRoomStore(() => 100);
  store.dispatch({ type: "stream_delta", payload: first });
  store.dispatch({ type: "stream_delta", payload: second });
  store.reconcile("A", [{ ...answer, reply_to: null }]);
  store.dispatch({ type: "message_created", payload: { ...answer, from_peer: "other" } });
  store.dispatch({ type: "message_created", payload: answer });
  store.dispatch({ type: "message_created", payload: { ...answer, reply_to: "q2" } });
  const state = store.getSnapshot("A");
  expect(state.recentWorkRecords.a1[0].text).toBe("first");
  expect(Object.values(state.liveStreams).map(s => s.message_id)).toEqual(["q2"]);
});

it("bounds settled history while retaining pending handoffs, active streams and recent replay guards", () => {
  const store = createRoomStore(() => 100);
  store.dispatch({ type: "stream_delta", payload: first });
  store.dispatch({ type: "message_created", payload: answer });
  store.dispatch({ type: "stream_delta", payload: second });
  store.reconcile("A", Array.from({ length: 1100 }, (_, i) => ({
    ...answer, id: "past-" + i, reply_to: "past-request-" + i,
  })));
  for (let i = 0; i < 520; i++) {
    const message_id = "request-" + i;
    const final = { ...answer, id: "final-" + i, reply_to: message_id };
    store.dispatch({ type: "stream_delta", payload: { ...first, message_id } });
    store.dispatch({ type: "message_created", payload: final });
    store.acknowledge("A", [final]);
  }
  store.dispatch({ type: "stream_delta", payload: first });
  store.dispatch({ type: "stream_delta", payload: { ...first, message_id: "request-519" } });
  const state = store.getSnapshot("A");
  expect(state.pendingMessages).toEqual([answer]);
  expect(state.recentWorkRecords.a1[0].text).toBe("first");
  expect(Object.values(state.liveStreams).map(s => s.message_id)).toEqual(["q2"]);
  expect(Object.keys(state.messageKeys).length).toBeLessThanOrEqual(513);
  expect(Object.keys(state.recentWorkRecords).length).toBeLessThanOrEqual(513);
  expect(state.messageKeys["final-519"]).toBeTruthy();
  expect(state.recentWorkRecords["final-0"]).toBeUndefined();
});
