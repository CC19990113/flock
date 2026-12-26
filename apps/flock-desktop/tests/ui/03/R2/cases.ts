import type { ChatMessage, MessageSearchHit } from "../../../../src/types";

// The Hub returns the most recent N messages in chronological order.
// m1 is newest, m501 is just outside the largest history window.
export const roomId = "room-a";
export const otherRoomId = "room-b";
const history: ChatMessage[] = Array.from({ length: 501 }, (_, i) => ({
  id: `m${501 - i}`,
  room_id: roomId,
  from_peer: "peer-a",
  from_session: "session-a",
  content: `Full message ${501 - i} with details beyond the snippet`,
  hop_count: 0,
  attachments: [{ name: `file-${501 - i}.txt` }],
  created_at: 1_000 + i,
}));

export const recent = { roomId, limit: 100, messages: history.slice(-100) } as const;
export const expanded = { roomId, limit: 500, messages: history.slice(-500) } as const;
export const outside: MessageSearchHit = { message: history[0], snippet: "…501…" };
export const historyError = new Error("History read failed");

export const searchCases = [
  { rank: 100, hit: { message: { ...history[401] }, snippet: "…100…" }, requests: [], index: 0 },
  { rank: 101, hit: { message: { ...history[400] }, snippet: "…101…" }, requests: [500], index: 399 },
  { rank: 500, hit: { message: { ...history[1] }, snippet: "…500…" }, requests: [500], index: 0 },
  { rank: 501, hit: outside, requests: [500], index: null },
];

// The top of m42 is 12.5px above the viewport. A user who has scrolled up
// even a few pixels is reading, including when only the last row grows.
export const reading = {
  roomId, scrollTop: 592.5, row: { id: "m42", offset: -12.5 },
};
export const anchorCases = [
  { event: "scroll up near bottom", height: 1_000, top: 580, expected: 592.5 },
  { event: "append or stream below", height: 1_200, top: 580, expected: 592.5 },
  { event: "prepend history", height: 2_000, top: 1_580, expected: 1_592.5 },
  { event: "expand earlier work record", height: 1_140, top: 720, expected: 732.5 },
  { event: "collapse earlier work record", height: 800, top: 380, expected: 392.5 },
  { event: "anchor evicted", height: 1_300, top: undefined, expected: 592.5 },
  { event: "shorter window", height: 820, top: undefined, expected: 420 },
  { event: "temporarily no overflow", height: 300, top: undefined, expected: 0 },
];

export const retries = {
  first: "delivery-a",
  second: "delivery-b",
  failure: new Error("Retry failed"),
  expectedWrites: ["delivery-a", "delivery-b", "delivery-b"],
};
