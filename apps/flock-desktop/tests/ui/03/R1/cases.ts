import type { ChatMessage, StreamDeltaPayload, WsUiEvent } from "../../../../src/types";

export const first: StreamDeltaPayload = {
  room_id: "A", peer_id: "agent", session_id: "session", message_id: "q1",
  kind: "thinking", delta: "first",
};

export const second: StreamDeltaPayload = { ...first, message_id: "q2", delta: "second" };

export const answer: ChatMessage = {
  id: "a1", room_id: "A", from_peer: "agent", from_session: "session",
  reply_to: "q1", content: "answer", created_at: 120, attachments: [], hop_count: 1,
};

const one = { type: "stream_delta", payload: first } as const;
const two = { type: "stream_delta", payload: second } as const;
const anonymous = {
  type: "stream_delta", payload: { ...first, message_id: null },
} as const;
const complete = { type: "message_created", payload: answer } as const;
const bySession = {
  type: "message_created", payload: { ...answer, reply_to: null },
} as const;

interface Scenario {
  name: string;
  events: WsUiEvent[];
  // Expected thinking text, in insertion order, for each room.
  live: Record<string, string[]>;
  records: Record<string, Record<string, string>>;
}

export const cases: Scenario[] = [
  {
    name: "same peer and session in two rooms without request IDs",
    events: [
      anonymous,
      { type: "stream_delta", payload: { ...anonymous.payload, room_id: "B", delta: "other" } },
      bySession,
    ],
    live: { A: [], B: ["other"] },
    records: { A: { a1: "first" }, B: {} },
  },
  {
    name: "same request ID in different rooms and peers",
    events: [
      one,
      { type: "stream_delta", payload: { ...first, room_id: "B", delta: "other" } },
      { type: "stream_delta", payload: { ...first, peer_id: "other", delta: "peer" } },
      complete,
    ],
    live: { A: ["peer"], B: ["other"] },
    records: { A: { a1: "first" }, B: {} },
  },
  {
    name: "exact reply wins over another longer stream in the same session",
    events: [
      one, two,
      { type: "stream_delta", payload: { ...second, kind: "tool_call", call_id: "call" } },
      complete,
    ],
    live: { A: ["second"] },
    records: { A: { a1: "first" } },
  },
  {
    name: "parallel replies can finish in reverse order, including one without a session",
    events: [
      one, two,
      { type: "message_created", payload: { ...answer, id: "a2", reply_to: "q2", from_session: null } },
      complete,
    ],
    live: { A: [] },
    records: { A: { a1: "first", a2: "second" } },
  },
  {
    name: "ambiguous session completion stays ignored after another reply finishes",
    events: [
      one, two, bySession,
      { type: "message_created", payload: { ...answer, id: "exact" } },
      bySession,
    ],
    live: { A: ["second"] },
    records: { A: { exact: "first" } },
  },
  {
    name: "same reply target in different sessions requires a disambiguating session",
    events: [
      one,
      { type: "stream_delta", payload: { ...first, session_id: "other", delta: "other" } },
      { type: "message_created", payload: { ...answer, from_session: null } },
    ],
    live: { A: ["first", "other"] },
    records: { A: {} },
  },
  {
    name: "a conflicting session must not steal a reply or fall back to another stream",
    events: [
      one,
      { type: "stream_delta", payload: { ...anonymous.payload, session_id: "other", delta: "other" } },
      { type: "message_created", payload: { ...answer, from_session: "other" } },
    ],
    live: { A: ["first", "other"] },
    records: { A: {} },
  },
  {
    name: "a delayed reply targeting a different request cannot use session fallback",
    events: [two, complete],
    live: { A: ["second"] },
    records: { A: {} },
  },
  {
    name: "a unique session may fill a missing request ID",
    events: [anonymous, complete],
    live: { A: [] },
    records: { A: { a1: "first" } },
  },
  {
    name: "a unique session may fill a missing reply target",
    events: [one, bySession],
    live: { A: [] },
    records: { A: { a1: "first" } },
  },
  {
    name: "a peer alone cannot identify even one live reply",
    events: [one, { type: "message_created", payload: { ...answer, from_session: null, reply_to: null } }],
    live: { A: ["first"] },
    records: { A: {} },
  },
  {
    name: "missing room is never inferred and does not consume a valid completion ID",
    events: [
      one,
      { type: "stream_delta", payload: { ...first, room_id: undefined, delta: "missing" } },
      { type: "stream_delta", payload: { ...first, room_id: "  ", delta: "blank" } },
      { type: "message_created", payload: { ...answer, room_id: "" } },
      complete,
    ],
    live: { A: [], "": [] },
    records: { A: { a1: "first" }, "": {} },
  },
  {
    name: "a repeated completion cannot finish the next uncorrelated turn",
    events: [anonymous, bySession, { type: "stream_delta", payload: { ...second, message_id: null } }, bySession],
    live: { A: ["second"] },
    records: { A: { a1: "first" } },
  },
  {
    name: "a completion older than the first observed delta cannot fall back by session",
    events: [anonymous, { type: "message_created", payload: { ...answer, created_at: 99, reply_to: null } }],
    live: { A: ["first"] },
    records: { A: {} },
  },
  {
    name: "late deltas after completion do not resurrect an answered request",
    events: [one, complete, two, one, complete],
    live: { A: ["second"] },
    records: { A: { a1: "first" } },
  },
  {
    name: "a completion can arrive before its first identified delta",
    events: [complete, one, two],
    live: { A: ["second"] },
    records: { A: {} },
  },
];
