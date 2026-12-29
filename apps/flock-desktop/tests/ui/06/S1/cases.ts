import type {
  SessionGraphEventResponse,
  SessionGraphRecallCard,
  SessionGraphRecallResponse,
  SessionGraphSearchResponse,
  SessionGraphSessionResponse,
  SessionGraphTimelineResponse,
  SessionGraphTimelineSession,
} from "../../../../src/types";

export const filters = {
  scopeId: 7, query: "  build  ", mode: "recall", node: "all",
  source: " claude ", workspace: " /demo ",
} as const;

export const expectedRequest = {
  operation: "recall", query: "build", node: "all", source: "claude",
  workspace: "/demo", limit: 20, offset: 0,
};

export const session: SessionGraphTimelineSession = {
  source: "claude", sessionId: "shared", workspace: "/demo", createdAt: 1,
  lastAt: 9, turns: 3, entries: 6,
};

export const untagged: SessionGraphRecallCard = {
  source: "claude", sessionId: "shared", workspace: "/demo", time: 9,
  chunkIdx: 0, startSeq: 10, endSeq: 14, digest: "build", files: [],
  score: 0.01, matchSignals: { bm25Rank: 2, vecScore: null },
};
export const east = { ...untagged, nodeId: "hub-e", peerPrefix: "east" };
export const west = { ...untagged, nodeId: "hub-w", peerPrefix: "west" };
export const warning = { hubId: "hub-s", displayName: "South", error: "timeout" };

export const recall: SessionGraphRecallResponse = {
  operation: "recall", cards: [east, west], total: 5, truncated: true,
  totalChars: 80, estimatedTokens: 24, nodeId: "local",
};
export const overlap: SessionGraphRecallResponse = {
  ...recall, cards: [west, { ...east, chunkIdx: 1, startSeq: 15, endSeq: 16 }],
  degraded: true, remoteErrors: [warning],
};
export const search: SessionGraphSearchResponse = {
  operation: "search", total: 1, truncated: true, remoteErrors: [warning],
  hits: [{
    sessionId: "shared", source: "claude", workspace: "/demo", time: 9,
    kind: "tool", seq: 12, snippet: "[build]", length: 70, peerPrefix: "east",
  }],
};
const taggedSessions = [
  { ...session, nodeId: "hub-e", peerPrefix: "east" },
  { ...session, nodeId: "hub-w", peerPrefix: "west" },
];
export const timeline: SessionGraphTimelineResponse = {
  operation: "timeline", sessions: taggedSessions,
  truncated: false, remoteErrors: [warning],
};

export const windowPage: SessionGraphSessionResponse = {
  operation: "session", session, nodeId: "hub-e", peerPrefix: "east",
  entries: [
    { seq: 10, kind: "assistant", time: 4, text: "running", clipped: false },
    { seq: 10, kind: "tool", time: 4, text: "build", clipped: false, folded: true, eventSeq: 11 },
  ],
  window: { startSeq: 8, endSeq: 16, aroundSeq: 12, windowTurns: 4, foldTools: true },
  truncated: true, nextSeq: 12, children: [], budgetChars: 10000, usedChars: 25,
};
export const moreEntries: SessionGraphSessionResponse = {
  ...windowPage,
  entries: [
    windowPage.entries[1],
    { seq: 12, kind: "user", time: 5, text: "ok", clipped: false },
  ],
  window: { ...windowPage.window, startSeq: 12, aroundSeq: null, windowTurns: null },
  truncated: false, nextSeq: null, usedChars: 11,
};
export const raw: SessionGraphEventResponse = {
  operation: "event", session, nodeId: "hub-e", peerPrefix: "east",
  event: { seq: 11, time: 4, type: "tool", data: { command: "demo" } },
  before: [], after: [],
};

export const nodeCases = [
  { node: "local", card: untagged, expected: "local" },
  { node: "east", card: untagged, expected: "east" },
  { node: "east", card: east, expected: "hub-e" },
  { node: "all", card: west, expected: "hub-w" },
  { node: "all", card: { ...untagged, peerPrefix: "east" }, expected: "east" },
  { node: "all", card: untagged, expected: null },
  { node: "all", card: { ...untagged, nodeId: " ", peerPrefix: "all" }, expected: null },
];

export const paging = {
  pages: [recall, overlap, { ...recall, cards: [east], truncated: false }],
  offsets: [0, 2, 4],
  expectedNodes: ["hub-e", "hub-w", "hub-e"],
  expectedStarts: [10, 10, 15],
};

export const invalidations = [
  { name: "close", action: { type: "closePreview" } },
  { name: "clear", action: { type: "reset" } },
  { name: "change node", action: { type: "submit", snapshot: { ...filters, node: "local" } } },
  { name: "change text", action: { type: "submit", snapshot: { ...filters, query: "ship" } } },
  { name: "change workspace", action: { type: "submit", snapshot: { ...filters, workspace: "/two" } } },
  { name: "change source", action: { type: "submit", snapshot: { ...filters, source: "kimi" } } },
  { name: "change Pi source", action: { type: "submit", snapshot: { ...filters, source: "pi" } } },
  { name: "change scope", action: { type: "submit", snapshot: { ...filters, scopeId: 8 } } },
] as const;
