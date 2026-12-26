import { describe, expect, test } from "vitest";
import { filterLogs, reduceLogPage } from "../../../../src/features/logs/model";
import {
  firstPage, filterFixtures, logEntry, page, pushedAfterThreePages, secondPage, thirdPage,
} from "./cases";

describe("07/L1 logs model", () => {
  test("loads 600 rows and keeps the selected row stable when a live row arrives", () => {
    let state = reduceLogPage({
      type: "request", requestId: "page-1", generation: 0, mode: "replace",
    });
    state = reduceLogPage(state, {
      type: "page", requestId: "page-1", generation: 0, mode: "replace", page: firstPage,
    });
    state = reduceLogPage(state, {
      type: "request", requestId: "page-2", generation: 0, mode: "append",
    });
    state = reduceLogPage(state, {
      type: "page", requestId: "page-2", generation: 0, mode: "append", page: secondPage,
    });
    state = reduceLogPage(state, {
      type: "request", requestId: "page-3", generation: 0, mode: "append",
    });
    state = reduceLogPage(state, {
      type: "page", requestId: "page-3", generation: 0, mode: "append", page: thirdPage,
    });
    state = reduceLogPage(state, { type: "select", id: "log-1" });

    expect(state.entries).toHaveLength(600);
    expect(state.entries.map((entry) => entry.seq)).toEqual(
      Array.from({ length: 600 }, (_, index) => 600 - index)
    );
    expect(state.selectedId).toBe("log-1");

    const pushed = reduceLogPage(state, { type: "push", entry: pushedAfterThreePages });
    expect(pushed.entries[0]?.id).toBe("log-601");
    expect(pushed.entries).toHaveLength(601);
    expect(pushed.totalCount).toBe(601);
    expect(pushed.selectedId).toBe("log-1");
  });

  test("rejects a page from before clear, then accepts a new generation", () => {
    let state = reduceLogPage({
      type: "request", requestId: "old", generation: 0, mode: "replace",
    });
    state = reduceLogPage(state, {
      type: "page", requestId: "old", generation: 0, mode: "replace", page: page([logEntry(2), logEntry(1)], 2),
    });
    state = reduceLogPage(state, { type: "request", requestId: "late", generation: 0, mode: "append" });
    const cleared = reduceLogPage(state, { type: "clear" });
    const late = reduceLogPage(cleared, {
      type: "page", requestId: "late", mode: "append", page: page([logEntry(0)], 3),
    });
    expect(late).toBe(cleared);
    expect(late.entries).toEqual([]);
    expect(late.generation).toBe(1);

    const freshRequest = reduceLogPage(cleared, {
      type: "request", requestId: "fresh", generation: cleared.generation, mode: "replace",
    });
    const fresh = reduceLogPage(freshRequest, {
      type: "page", requestId: "fresh", generation: cleared.generation, mode: "replace",
      page: page([logEntry(9)], 1),
    });
    expect(fresh.entries.map((entry) => entry.seq)).toEqual([9]);
  });

  test("combines source and result filters without dropping the query constraint", () => {
    expect(filterLogs(filterFixtures, { source: "mcp", result: "failed" }))
      .toEqual([filterFixtures[0]]);
    expect(filterLogs(filterFixtures, { source: "mcp", result: "ok", query: "read" }))
      .toEqual([filterFixtures[1]]);
    expect(filterLogs(filterFixtures, { source: "worker", result: "failed" }))
      .toEqual([filterFixtures[2]]);
  });

  test("replaces a duplicate push in place and keeps selection by ID", () => {
    let state = reduceLogPage({ type: "page", page: page([logEntry(2), logEntry(1)], 2) });
    state = reduceLogPage(state, { type: "select", id: "log-1" });
    state = reduceLogPage(state, {
      type: "push", entry: logEntry(1, { output: "updated result", timestamp_ms: 1_750_000_000_999 }),
    });
    expect(state.entries).toHaveLength(2);
    expect(state.entries.find((entry) => entry.id === "log-1")?.output).toBe("updated result");
    expect(state.selectedId).toBe("log-1");
    expect(state.totalCount).toBe(2);
  });
});
