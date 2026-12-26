import { describe, expect, it } from "vitest";
import { reduceQuery, type QueryState } from "../../../../src/features/sessiongraph/query/model";
import {
  east, expectedRequest, filters, invalidations, moreEntries, nodeCases,
  paging, raw, recall, search, session, timeline, untagged, warning, west, windowPage,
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

  it("retains same-sequence siblings, clips page overlap and stops a nonadvancing cursor", () => {
    const first = loaded();
    const more = reduceQuery(first, { type: "morePreview" });
    const ticket = more.preview!.pending!;
    expect(ticket.request).toMatchObject({ node: east.nodeId, start_seq: 12, end_seq: 16 });
    expect(reduceQuery(more, { type: "morePreview" })).toBe(more);
    const done = reduceQuery(more, { type: "resolve", ticket, response: moreEntries });
    expect(done.preview?.data?.entries.map(entry => entry.kind)).toEqual(["assistant", "tool", "user"]);
    expect(done.preview?.data?.window).toEqual(windowPage.window);
    expect(done.preview?.data?.usedChars).toBe(36);
    expect(reduceQuery(done, { type: "morePreview" })).toBe(done);
    const stalled = reduceQuery(more, {
      type: "resolve", ticket, response: { ...moreEntries, entries: [], truncated: true, nextSeq: 12 },
    });
    expect(stalled.preview?.data?.nextSeq).toBeNull();
    expect(reduceQuery(stalled, { type: "morePreview" })).toBe(stalled);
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
