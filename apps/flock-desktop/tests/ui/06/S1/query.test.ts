import { describe, expect, it, vi } from "vitest";
import { appendRows, feedKey, readFeedPage } from "../../../../src/features/sessiongraph/query/model/feed";
import { mergeWindow } from "../../../../src/features/sessiongraph/query/model/preview";
import { memoryShortcut, resolveTargetNode } from "../../../../src/components/memory/memoryUtils";
import { reduceQuery, type QueryState } from "../../../../src/features/sessiongraph/query/model";
import {
  east, expectedRequest, filters, invalidations, moreEntries, nodeCases,
  overlap, paging, raw, recall, search, session, timeline, untagged, warning, west, windowPage,
} from "./cases";

function start() {
  return reduceQuery(undefined, { type: "submit", snapshot: filters });
}

function listed() {
  const state = start();
  return reduceQuery(state, { type: "resolve", ticket: state.list.pending!, response: recall });
}

function open(state = listed(), index = 0) {
  return reduceQuery(state, { type: "openPreview", key: state.list.data!.rows[index].key });
}

function loaded() {
  const state = open();
  return reduceQuery(state, { type: "resolve", ticket: state.preview!.pending!, response: windowPage });
}

function withEvent() {
  return reduceQuery(loaded(), { type: "openEvent", seq: 11 });
}

describe("SessionGraph query snapshots", () => {
  it("captures filters before the draft changes and advances by received rows, not unique rows", () => {
    const draft = { ...filters, query: " build ", node: "all", workspace: "/demo", source: "claude" };
    let state = reduceQuery(undefined, { type: "submit", snapshot: draft });
    Object.assign(draft, { node: "hub-s", query: "other", workspace: "/", source: "kimi" });
    for (const [index, response] of paging.pages.entries()) {
      const ticket = state.list.pending!;
      expect(ticket.request).toEqual({ ...expectedRequest, offset: paging.offsets[index] });
      expect(reduceQuery(state, { type: "nextPage" })).toBe(state);
      state = reduceQuery(state, { type: "resolve", ticket, response });
      expect(reduceQuery(state, { type: "resolve", ticket, response })).toBe(state);
      if (index < 2) state = reduceQuery(state, { type: "nextPage" });
    }
    const data = state.list.data!;
    expect(data.rows.map(row => row.node)).toEqual(paging.expectedNodes);
    expect(data.rows.map(row => row.startSeq)).toEqual(paging.expectedStarts);
    expect(new Set(data.rows.map(row => row.key)).size).toBe(3);
    expect(data.degraded).toBe(true);
    expect(data.remoteErrors).toEqual([warning]);
    expect(reduceQuery(state, { type: "nextPage" })).toBe(state);
  });

  it.each(nodeCases)("routes $node to $expected or requires a new query", ({ node, card, expected }) => {
    let state = reduceQuery(undefined, { type: "submit", snapshot: { ...filters, node } });
    state = reduceQuery(state, {
      type: "resolve", ticket: state.list.pending!, response: { ...recall, cards: [card] },
    });
    const preview = open(state).preview!;
    if (expected === null) {
      expect(preview.error?.code).toBe("requery");
      expect(preview.pending).toBeNull();
    } else {
      expect(preview.pending?.request).toMatchObject({
        operation: "session", session_id: "shared", node: expected,
        around_seq: 12, fold_tools: true, window_turns: 4,
      });
    }
  });

  it("rejects foreign rows and deduplicates tagged and old untagged pages for one node", () => {
    const state = reduceQuery(undefined, { type: "submit", snapshot: { ...filters, node: "east" } });
    const ticket = state.list.pending!;
    for (const card of [west, { ...east, source: "kimi" }]) {
      const bad = reduceQuery(state, { type: "resolve", ticket, response: { ...recall, cards: [card] } });
      expect(bad.list.error?.code).toBe("invalidResponse");
      expect(bad.list.data).toBeNull();
    }
    const legacy = reduceQuery(state, {
      type: "resolve", ticket, response: { ...recall, cards: [untagged] },
    });
    const more = reduceQuery(legacy, { type: "nextPage" });
    const done = reduceQuery(more, {
      type: "resolve", ticket: more.list.pending!, response: { ...recall, cards: [east] },
    });
    expect(done.list.data?.rows).toHaveLength(1);
  });

  it("ignores a late search, including superseded failures, even when the same query is repeated", () => {
    const first = start();
    const next = reduceQuery(first, { type: "submit", snapshot: filters });
    const ticket = first.list.pending!;
    expect(reduceQuery(next, { type: "resolve", ticket, response: recall })).toBe(next);
    expect(reduceQuery(next, { type: "reject", ticket, message: "old" })).toBe(next);
    expect(reduceQuery(next, { type: "resolve", ticket: next.list.pending!, response: recall })
      .list.data?.rows).toHaveLength(2);
  });

  it("distinguishes v4 fallback, null vector signal and partial results with no matches", () => {
    const state = start();
    const ticket = state.list.pending!;
    expect(listed().list.data?.degraded).toBe(false);
    const fallback = reduceQuery(state, {
      type: "resolve", ticket, response: { ...recall, cards: [untagged], degraded: true },
    });
    expect(fallback.list.data?.degraded).toBe(true);
    expect(fallback.list.data?.rows[0].item).toMatchObject({ matchSignals: { vecScore: null } });
    const partial = reduceQuery(state, {
      type: "resolve", ticket,
      response: { ...recall, total: 0, cards: [], remoteErrors: [warning], truncated: true },
    });
    expect(partial.list.data).toMatchObject({ rows: [], remoteErrors: [warning], nextOffset: null });
    expect(partial.list.error).toBeNull();
  });

  it("retains search warnings and treats clipped snippets with no extra hits as terminal", () => {
    const state = reduceQuery(undefined, { type: "submit", snapshot: { ...filters, mode: "search" } });
    const ticket = state.list.pending!;
    expect(ticket.request).toMatchObject({ operation: "search", dedupe_by_session: true });
    const result = reduceQuery(state, { type: "resolve", ticket, response: search });
    expect(result.list.data).toMatchObject({ truncated: true, nextOffset: null, remoteErrors: [warning] });
    expect(open(result).preview?.pending?.request).toMatchObject({ node: "east", around_seq: 12 });
  });

  it("uses timeline for blank text, keeps distinct nodes and propagates partial failures", () => {
    const state = reduceQuery(undefined, { type: "submit", snapshot: { ...filters, query: " " } });
    const ticket = state.list.pending!;
    expect(ticket.request.operation).toBe("timeline");
    expect(ticket.request.query).toBeUndefined();
    const result = reduceQuery(state, { type: "resolve", ticket, response: timeline });
    expect(result.list.data?.rows.map(row => row.node)).toEqual(["hub-e", "hub-w"]);
    expect(result.list.data?.remoteErrors).toEqual([warning]);
    expect(open(result, 1).preview?.pending?.request.node).toBe("hub-w");
  });

  it("preserves the last success on failed refresh, malformed data or failed pagination", () => {
    const state = listed();
    const fresh = reduceQuery(state, { type: "submit", snapshot: filters });
    for (const response of [search, { ...recall, cards: null }, { ...recall, cards: [{}] }]) {
      const failed = reduceQuery(fresh, { type: "resolve", ticket: fresh.list.pending!, response });
      expect(failed.list.data).toBe(state.list.data);
      expect(failed.list.error?.code).toBe("invalidResponse");
      expect(failed.list.pending).toBeNull();
    }
    const more = reduceQuery(state, { type: "nextPage" });
    const failed = reduceQuery(more, { type: "reject", ticket: more.list.pending!, message: "offline" });
    expect(failed.list.error?.message).toBe("offline");
    expect(failed.list.data).toBe(state.list.data);
    const retry = reduceQuery(failed, { type: "nextPage" });
    expect(retry.list.pending!.request.offset).toBe(2);
    const switched = reduceQuery(failed, { type: "submit", snapshot: { ...filters, node: "west" } });
    expect(switched.list.data).toBeNull();
  });
});

describe("SessionGraph anchor reads", () => {
  it.each(invalidations)("discards delayed session, continuation and event after $name", ({ action }) => {
    const loading = open();
    const more = reduceQuery(loaded(), { type: "morePreview" });
    const event = withEvent();
    const reads = [
      [loading, loading.preview!.pending!, windowPage],
      [more, more.preview!.pending!, moreEntries],
      [event, event.preview!.event!.pending!, raw],
    ] as const;
    for (const [before, ticket, response] of reads) {
      const after = reduceQuery(before, action);
      expect(after.preview).toBeNull();
      expect(reduceQuery(after, { type: "resolve", ticket, response })).toBe(after);
      expect(reduceQuery(after, { type: "reject", ticket, message: "late" })).toBe(after);
    }
  });

  it("isolates reopen, different node and refolding generations", () => {
    const old = open();
    const ticket = old.preview!.pending!;
    const reopened = open(reduceQuery(old, { type: "closePreview" }));
    const other = open(old, 1);
    const refold = reduceQuery(old, { type: "openPreview", key: old.preview!.row.key, foldTools: false });
    for (const state of [reopened, other, refold]) {
      expect(reduceQuery(state, { type: "resolve", ticket, response: windowPage })).toBe(state);
    }
    expect(other.preview?.pending?.request.node).toBe(west.nodeId);
    expect(refold.preview?.pending?.request.fold_tools).toBe(false);
  });

  it("does not invalidate independent list and event reads when the window page fails", () => {
    const state = withEvent();
    const page = reduceQuery(state, { type: "nextPage" });
    const more = reduceQuery(page, { type: "morePreview" });
    const failed = reduceQuery(more, {
      type: "reject", ticket: more.preview!.pending!, message: "timeout",
    });
    expect(failed.preview?.data).toBe(state.preview?.data);
    expect(failed.preview?.error?.message).toBe("timeout");
    const event = reduceQuery(failed, {
      type: "resolve", ticket: state.preview!.event!.pending!, response: raw,
    });
    const result = reduceQuery(event, {
      type: "resolve", ticket: page.list.pending!, response: paging.pages[1],
    });
    expect(result.preview?.event?.data?.event).toEqual(raw.event);
    expect(result.list.data?.rows).toHaveLength(3);
    expect(reduceQuery(result, { type: "morePreview" }).preview?.pending?.request.start_seq).toBe(12);
  });

  it("retains same-sequence siblings, clips overlap and retries a nonadvancing cursor", () => {
    const first = loaded();
    const more = reduceQuery(first, { type: "morePreview" });
    const ticket = more.preview!.pending!;
    expect(ticket.request).toMatchObject({ node: east.nodeId, start_seq: 12, end_seq: undefined });
    expect(reduceQuery(more, { type: "morePreview" })).toBe(more);
    const done = reduceQuery(more, { type: "resolve", ticket, response: moreEntries });
    expect(done.preview?.data?.entries.map(entry => entry.kind)).toEqual(["assistant", "tool", "user"]);
    expect(done.preview?.data?.window).toEqual(windowPage.window);
    expect(done.preview?.data?.usedChars).toBe(36);
    expect(reduceQuery(done, { type: "morePreview" })).toBe(done);
    const stalled = reduceQuery(more, {
      type: "resolve", ticket, response: { ...moreEntries, entries: [], truncated: true, nextSeq: 12 },
    });
    expect(stalled.preview?.status).toBe("cursor-stalled");
    expect(stalled.preview?.data).toBe(first.preview?.data);
    expect(stalled.preview?.error).toMatchObject({
      code: "invalidResponse", direction: "morePreview", continuation: true,
    });
    expect(reduceQuery(stalled, { type: "morePreview" }).preview?.pending?.request).toEqual(ticket.request);
  });

  it("binds raw events to their preview, ignoring late completions after collapse", () => {
    const state = withEvent();
    const ticket = state.preview!.event!.pending!;
    expect(ticket.request).toEqual({ operation: "event", node: "hub-e", session_id: "shared", seq: 11 });
    const closed = reduceQuery(state, { type: "closeEvent" });
    expect(reduceQuery(closed, { type: "resolve", ticket, response: raw })).toBe(closed);
    const done = reduceQuery(state, { type: "resolve", ticket, response: raw });
    expect(done.preview?.event?.data?.event).toEqual(raw.event);
    expect(reduceQuery(done, { type: "closePreview" }).preview).toBeNull();
  });

  it("rejects mismatched node, session and event identities", () => {
    const check = (state: QueryState, response: unknown) => {
      const preview = state.preview!;
      const ticket = (preview.event ?? preview).pending!;
      const result = reduceQuery(state, { type: "resolve", ticket, response }).preview!;
      expect((result.event ?? result).error?.code).toBe("invalidResponse");
      expect((result.event ?? result).data).toBeNull();
    };
    check(open(), { ...windowPage, nodeId: "hub-w" });
    check(open(), { ...windowPage, session: { ...session, sessionId: "other" } });
    check(withEvent(), { ...raw, event: { ...raw.event, seq: 99 } });
  });
});

describe("workbench pagination", () => {
  it("rejects a retry page owned by another hub without removing the pending warning", () => {
    const first = readFeedPage({ ...recall, remoteErrors: [warning], degraded: true }, 0);
    expect(() => readFeedPage({ ...recall, cards: [east] }, 0, first, warning.hubId))
      .toThrow(/node/i);
    expect(first.remoteErrors).toEqual([warning]);
    expect(first.cards).toEqual([east, west]);
  });

  it("rejects malformed federation diagnostics before they reach the workbench", () => {
    for (const invalid of [
      { unavailableNodes: [{ hubId: "hub-s", displayName: "South", reason: {} }] },
      { remoteErrors: [{ ...warning, hubId: 1 }] },
    ]) {
      expect(() => readFeedPage({ ...recall, ...invalid } as unknown as typeof recall, 0)).toThrow();
    }
  });

  it.each(["candidateCapped", "snippetsClipped"] as const)(
    "ends a clipped page without offering a phantom continuation for %s", flag => {
      const unavailableNodes = [{ hubId: "hub-s", displayName: "South", reason: "offline" }];
      const response = { ...recall, hasMore: false, [flag]: true, unavailableNodes };
      const state = start();
      const result = reduceQuery(state, { type: "resolve", ticket: state.list.pending!, response });
      for (const page of [readFeedPage(response, 0), result.list.data]) {
        expect(page).toMatchObject({
          hasMore: false, [flag]: true, unavailableNodes, status: "clipped", nextOffset: null,
        });
      }
    }
  );

  it("honors explicit continuation metadata and pauses on a non-advancing offset", () => {
    const response = { ...recall, total: 2, truncated: false, hasMore: true, nextOffset: 4 };
    const first = readFeedPage(response, 0);
    expect(first).toMatchObject({ hasMore: true, nextOffset: 4, status: "ok" });
    const blocked = readFeedPage({ ...overlap, hasMore: true, nextOffset: 4 }, 4, first);
    expect(blocked).toMatchObject({ status: "cursor-stalled", nextOffset: null, retryOffset: 4 });
    const uncertain = readFeedPage({ ...recall, cards: [{ ...east, sessionId: " " }] }, 4, first);
    expect(uncertain).toMatchObject({ status: "identity-uncertain", cards: first.cards, retryOffset: 4 });
  });

  it("clears a recovered hub without masking independent degradation", () => {
    const partial = { ...recall, remoteErrors: [warning], degraded: true };
    for (const degradedReason of [undefined, "index unavailable"]) {
      const first = readFeedPage({ ...partial, degradedReason }, 0);
      const done = readFeedPage({ ...recall, cards: [untagged] }, 0, first, warning.hubId);
      expect(done.remoteErrors).toEqual([]);
      expect(done.degraded).toBe(!!degradedReason);
      expect(done.nextOffset).toBe(first.nextOffset);
    }
  });

  it("keeps the wire cursor independent of unique cards and isolated across stalled retries", () => {
    const first = readFeedPage({ ...recall, cards: [east, east, west], total: 12 }, 0);
    expect(first).toMatchObject({ nextOffset: 3, cards: [east, west], status: "ok" });
    const second = readFeedPage({ ...overlap, total: 12 }, first.nextOffset!, first);
    expect(second.cards).toHaveLength(3);
    expect(second.nextOffset).toBe(5);
    const stalled = readFeedPage({ ...overlap, total: 12 }, second.nextOffset!, second);
    expect(stalled).toMatchObject({ status: "cursor-stalled", retryOffset: 5, nextOffset: null });
    expect(stalled.estimatedTokens).toBe(second.estimatedTokens);
    const response = { ...recall, cards: [west, { ...west, chunkIdx: 3 }], total: 12 };
    const retried = readFeedPage(response, stalled.retryOffset!, stalled);
    expect(retried).toMatchObject({ nextOffset: 7, retryOffset: null, status: "ok" });
    expect(retried.cards).toHaveLength(4);
    expect(readFeedPage(response, 5, stalled)).toEqual(retried);
    expect(first.cards).toHaveLength(2);
    expect(stalled.cards).toHaveLength(3);
    const replay = readFeedPage({ ...overlap, total: 12 }, 5, stalled);
    expect(replay.cards).toHaveLength(3);
    expect(replay.nextOffset).toBe(7);
    expect(replay.seen).not.toBe(stalled.seen);
    const boundary = readFeedPage({ ...recall, cards: [west], total: 12 }, 3, first);
    expect(boundary.nextOffset).toBe(4);
    expect(boundary.cards).toHaveLength(2);
  });

  it("allows retry when a repeated page reaches the reported total", () => {
    const first = readFeedPage({ ...recall, total: 4 }, 0);
    const stalled = readFeedPage({ ...recall, total: 4 }, 2, first);
    expect(stalled.status).toBe("cursor-stalled");
    expect(stalled.retryOffset).toBe(2);
    const done = readFeedPage({ ...overlap, total: 4 }, stalled.retryOffset!, stalled);
    expect(done.status).toBe("clipped");
    expect(done.cards).toHaveLength(3);
    expect(done.retryOffset).toBeNull();
  });

  it("isolates ALL node retries, preserving pagination and unrelated warnings", () => {
    const other = { ...warning, hubId: "hub-n", displayName: "North" };
    const first = readFeedPage({ ...recall, remoteErrors: [warning], degraded: true }, 0);
    const updated = { ...warning, error: "503" };
    const second = readFeedPage({ ...overlap, remoteErrors: [updated, other] }, 2, first);
    expect(second.remoteErrors).toEqual([updated, other]);
    const done = readFeedPage({ ...recall, cards: [untagged] }, 0, second, warning.hubId);
    expect(done.remoteErrors).toEqual([other]);
    expect(done.cards.at(-1)?.nodeId).toBe(warning.hubId);
    expect(done.nextOffset).toBe(second.nextOffset);
    expect(done.degraded).toBe(true);
    expect(second.remoteErrors).toEqual([updated, other]);
  });

  it("distinguishes the same file and the same session on different hubs", () => {
    const file = { path: "main.ts", count: 1, lastAt: 5, sessionIds: ["shared"], tools: [] };
    const a = { ...file, nodeId: "hub-e" };
    const b = { ...file, nodeId: "all", peerPrefix: "west" };
    const files = readFeedPage({
      operation: "touched", files: [a, a, b], total: 6, truncated: true,
      degraded: true, remoteErrors: [warning],
    }, 0);
    expect(files).toMatchObject({ files: [a, b], nextOffset: 3, degraded: true, remoteErrors: [warning] });
    expect(resolveTargetNode(b, "all")).toBe("west");
    const top = readFeedPage({ ...timeline, truncated: true }, 0);
    expect(new Set(top.sessions.map(feedKey)).size).toBe(2);
    const repeated = readFeedPage({ ...timeline, sessions: [], truncated: true }, 2, top);
    expect(repeated).toMatchObject({ sessions: top.sessions, retryOffset: 2, status: "cursor-stalled" });
    expect(appendRows(top.sessions, top.sessions)).toEqual(top.sessions);
    expect(resolveTargetNode({ nodeId: " All ", peerPrefix: " " }, " ALL ")).toBeUndefined();
    expect(resolveTargetNode({ nodeId: "  " }, " east ")).toBe("east");
  });

  it("propagates the four cursor states to the reducer and keeps failures retryable", () => {
    const state = listed();
    expect(state.list.status).toBe("ok");
    const more = reduceQuery(state, { type: "nextPage" });
    const ticket = more.list.pending!;
    const failed = reduceQuery(more, { type: "reject", ticket, message: "timeout" });
    const retry = reduceQuery(failed, { type: "nextPage" });
    const last = reduceQuery(retry, { type: "reject", ticket: retry.list.pending!, message: "503" });
    expect(last.list.error?.message).toBe("503");
    expect(last.list.status).toBe("ok");
    expect(reduceQuery(last, { type: "resolve", ticket, response: overlap })).toBe(last);
    for (const [response, status] of [
      [{ ...recall, cards: [] }, "cursor-stalled"],
      [recall, "cursor-stalled"],
      [{ ...recall, total: 4 }, "cursor-stalled"],
      [{ ...overlap, total: 4 }, "clipped"],
      [{ ...overlap, truncated: false }, "complete"],
    ] as const) {
      const result = reduceQuery(more, { type: "resolve", ticket, response });
      expect(result.list.status).toBe(status);
      expect(result.list.data?.status).toBe(status);
      expect(result.list.data?.nextOffset).toBeNull();
    }
  });

  it.each([search, timeline])("preserves $operation degradation even on a terminal page", response => {
    const snapshot = response.operation === "search"
      ? { ...filters, mode: "search" as const } : { ...filters, query: "" };
    const first = reduceQuery(undefined, { type: "submit", snapshot });
    const done = reduceQuery(first, {
      type: "resolve", ticket: first.list.pending!, response: { ...response, degraded: true },
    });
    expect(done.list.data).toMatchObject({ degraded: true, remoteErrors: [warning] });
  });
});

describe("bidirectional session windows", () => {
  function earlier() {
    const first = open();
    const next = reduceQuery(first, {
      type: "resolve", ticket: first.preview!.pending!, response: { ...windowPage, prevSeq: 9 },
    });
    return reduceQuery(next, { type: "earlierPreview" });
  }

  it.each([null, 16])("pages bounded windows from the first included sequence (%s)", boundedEndSeq => {
    const first = open();
    const window = { ...windowPage.window, boundedEndSeq };
    const loaded = reduceQuery(first, {
      type: "resolve", ticket: first.preview!.pending!, response: { ...windowPage, window, prevSeq: 10 },
    });
    const up = reduceQuery(loaded, { type: "earlierPreview" });
    expect(up.preview?.pending?.request.before_seq).toBe(10);
    const next = reduceQuery(up, {
      type: "resolve", ticket: up.preview!.pending!, response: {
        ...windowPage, window, prevSeq: 8, entries: [{ ...windowPage.entries[0], seq: 8 }],
      },
    });
    expect(next.preview?.data?.entries.map(entry => entry.seq)).toEqual([8, 10, 10]);
    expect(next.preview?.data?.nextSeq).toBe(12);
    const again = reduceQuery(next, { type: "earlierPreview" });
    expect(again.preview?.pending?.request.before_seq).toBe(8);
    const stalled = reduceQuery(again, {
      type: "resolve", ticket: again.preview!.pending!, response: {
        ...windowPage, window, prevSeq: 8, entries: [{ ...windowPage.entries[0], seq: 8 }],
      },
    });
    expect(stalled.preview?.status).toBe("cursor-stalled");
    expect(stalled.preview?.data).toBe(next.preview?.data);
  });

  it.each([9, 10, -1, 8, 7.5])("stops an unsafe predecessor %s and preserves the forward cursor", prevSeq => {
    const state = earlier();
    const ticket = state.preview!.pending!;
    expect(ticket.request.before_seq).toBe(10);
    const done = reduceQuery(state, {
      type: "resolve", ticket, response: {
        ...windowPage, prevSeq, entries: [{ ...windowPage.entries[0], seq: 8 }],
      },
    });
    expect(done.preview?.status).toBe("cursor-stalled");
    expect(done.preview?.data).toBe(state.preview?.data);
    expect(done.preview?.data).toMatchObject({ prevSeq: 9, nextSeq: 12, entries: windowPage.entries });
    expect(done.preview?.error).toMatchObject({
      code: "invalidResponse", direction: "earlierPreview", continuation: true,
    });
    expect(reduceQuery(done, { type: "earlierPreview" }).preview?.pending?.request).toEqual(ticket.request);
  });

  it("includes the previous sequence itself at the exclusive upper boundary", () => {
    const state = earlier();
    const ticket = state.preview!.pending!;
    const done = reduceQuery(state, {
      type: "resolve", ticket, response: {
        ...windowPage, prevSeq: 7, entries: [{ ...windowPage.entries[0], seq: 9 }],
      },
    });
    expect(done.preview?.data?.entries.map(entry => entry.seq)).toEqual([9, 10, 10]);
    expect(done.preview?.data?.prevSeq).toBe(7);
    expect(done.preview?.status).toBe("ok");
  });

  it("accepts a null predecessor, even for an empty last page, and preserves siblings", () => {
    const state = earlier();
    const ticket = state.preview!.pending!;
    const done = reduceQuery(state, {
      type: "resolve", ticket, response: { ...windowPage, entries: [], prevSeq: null },
    });
    expect(done.preview?.data?.inspectorContinuationError).toBeUndefined();
    expect(done.preview?.data?.prevSeq).toBeNull();
    expect(done.preview?.data?.entries).toEqual(windowPage.entries);
    const previous = mergeWindow({
      ...windowPage, prevSeq: 4, entries: windowPage.entries.map(row => ({ ...row, seq: 6 })),
    }, { before_seq: 9 }, windowPage);
    expect(previous.prevSeq).toBe(4);
    expect(previous.entries.map(row => row.seq)).toEqual([6, 6, 10, 10]);
    const entries = [windowPage.entries[1], { ...windowPage.entries[1], eventSeq: 14 }];
    const next = mergeWindow({ ...moreEntries, entries }, { start_seq: 10 }, previous);
    expect(next.entries.map(entry => entry.eventSeq)).toEqual([undefined, 11, undefined, 11, 14]);
    expect(next.prevSeq).toBe(4);
  });

  it("stops empty advancing cursors and reports clipping separately", () => {
    const bad = mergeWindow({ ...windowPage, entries: [], prevSeq: 2 }, { before_seq: 9 }, windowPage);
    expect(bad.prevSeq).toBeNull();
    expect(bad.inspectorContinuationError).toBeTruthy();
    const state = open();
    const result = reduceQuery(state, {
      type: "resolve", ticket: state.preview!.pending!, response: { ...windowPage, nextSeq: null },
    });
    expect(result.preview?.status).toBe("clipped");
  });
});

describe("workbench keyboard shortcuts", () => {
  const key = (values: Partial<KeyboardEvent>) => memoryShortcut({
    key: "ArrowDown", metaKey: false, ctrlKey: false, ...values,
  } as KeyboardEvent);

  it("leaves consumed keys, auto-repeat, composition and modified navigation alone", () => {
    for (const flags of [
      { defaultPrevented: true }, { repeat: true }, { keyCode: 229 }, { isComposing: true },
      { shiftKey: true }, { ctrlKey: true }, { altKey: true }, { metaKey: true },
    ]) expect(key(flags)).toBeNull();
    expect(key({ key: "K", metaKey: true, shiftKey: true })).toBeNull();
    expect(key({ key: "Escape", altKey: true })).toBeNull();
  });

  it("reserves editing shortcuts for fields and Escape for the active layer", () => {
    class Control {
      constructor(readonly selector: string) {}
      closest(selectors: string) { return selectors.split(",").includes(this.selector) ? this : null; }
    }
    vi.stubGlobal("Element", Control);
    for (const selector of [
      "input", "textarea", "button", "select", "summary", "[role=menu]",
      "[role=combobox]", "[role=listbox]", "[role=dialog]", "[aria-expanded]",
    ]) {
      const target = new Control(selector) as unknown as EventTarget;
      expect(key({ target })).toBeNull();
      const layer = ["[role=menu]", "[role=listbox]", "[role=dialog]"].includes(selector);
      const field = ["input", "textarea", "select", "[role=combobox]"].includes(selector);
      expect(key({ target, key: "Escape" })).toBe(layer ? null : "escape");
      expect(key({ target, key: "k", ctrlKey: true })).toBe(layer || field ? null : "focus");
      expect(key({ target, key: "K", metaKey: true })).toBe(layer || field ? null : "focus");
    }
    expect(key({})).toBe("next");
    expect(key({ key: "ArrowUp" })).toBe("previous");
  });
});
