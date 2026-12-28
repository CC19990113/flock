import { describe, expect, it } from "vitest";
import {
  initialSyncRun, isTerminalSyncPhase, reduceSyncRun, selectProgress, UNCONFIRMED_STOP, type SyncRunState,
} from "../../../../src/features/sessiongraph/sync/model";
import { active, foreground } from "./cases";

const frame = (run_id: string, phase = "parsing") => ({ ...active.progress, run_id, phase });
const start = (state: SyncRunState, runId: string) => reduceSyncRun(state, { type: "started", runId });
const push = (state: SyncRunState, id: string, phase?: string) =>
  reduceSyncRun(state, { type: "push", progress: frame(id, phase) });
const first = start(initialSyncRun, "first");

describe("Run identity and delivery order", () => {
  it.each(["", " ", "\t\n"])("rejects a blank ID %j on every transport", id => {
    expect(start(initialSyncRun, id)).toBe(initialSyncRun);
    expect(push(initialSyncRun, id)).toBe(initialSyncRun);
    const poll = { type: "poll", progress: frame(id), revision: first.revision } as const;
    expect(reduceSyncRun(first, { ...poll, syncing: true })).toBe(first);
    expect(reduceSyncRun(first, { ...poll, syncing: false })).toEqual({ ...first, pollError: UNCONFIRMED_STOP });
    expect(reduceSyncRun(initialSyncRun, { type: "setup", revision: 0, setup: {
      initialized: true, syncing: true, updated_at: 0, enabled_sources: [], progress: frame(id),
    } })).toBe(initialSyncRun);
  });

  it("switches atomically and lets neither an old report nor its late running frames leak through", () => {
    const finished = push(first, "first", "done");
    const next = start(finished, "second");
    expect(next).toMatchObject({ active: true, progress: null, expectedRunId: "second" });
    expect(start(next, "first")).toBe(next);
    for (const phase of ["parsing", "done", "error", "idle"]) {
      for (const id of ["first", "other", " second "]) {
        expect(push(next, id, phase)).toBe(next);
        expect(reduceSyncRun(next, { type: "poll", syncing: false, progress: frame(id, phase), revision: next.revision })).toBe(next);
      }
    }
    expect(reduceSyncRun(next, { type: "setup", revision: next.revision, setup: {
      initialized: true, syncing: false, updated_at: 0, enabled_sources: [], progress: finished.progress,
    } })).toBe(next);
  });

  it.each(["done", "error", "cancelled"])("seals %s before the POST resolves", phase => {
    const fast = push(initialSyncRun, "first", phase);
    expect(isTerminalSyncPhase(phase)).toBe(true);
    expect(start(fast, "first")).toBe(fast);
    expect(push(fast, "first")).toBe(fast);
    expect(push(fast, "first", "error")).toBe(fast);
    expect(reduceSyncRun(fast, { type: "poll", syncing: true, progress: frame("first"), revision: fast.revision })).toBe(fast);
    expect(selectProgress({ syncing: true, progress: fast.progress }, foreground))
      .toMatchObject({ terminal: true, running: false, animate: false, phase });

    let pending = reduceSyncRun(fast, { type: "pending", pending: true });
    pending = push(pending, "second", phase);
    pending = push(pending, "second");
    pending = push(pending, "unrelated", "error");
    expect(pending.progress).toBe(fast.progress);
    expect(start(pending, "second")).toMatchObject({
      expectedRunId: "second", active: false, progress: frame("second", phase), pending: null,
    });
  });

  it.each(["done", "error", "cancelled"])("allows one late %s after idle without reopening the run", phase => {
    const idle = push(initialSyncRun, "first", "idle");
    expect(start(idle, "first")).toBe(idle);
    expect(selectProgress({ syncing: true, progress: idle.progress }, foreground))
      .toMatchObject({ terminal: true, running: false, animate: false, phase: "idle" });
    expect(push(idle, "first")).toBe(idle);
    expect(reduceSyncRun(idle, { type: "poll", syncing: true, progress: frame("first"), revision: idle.revision })).toBe(idle);
    expect(push(idle, "unrelated", phase)).toBe(idle);
    const final = push(idle, "first", phase);
    expect(final).toMatchObject({ active: false, progress: frame("first", phase) });
    expect(push(final, "first", "error")).toBe(final);

    const pending = reduceSyncRun(idle, { type: "pending", pending: true });
    const buffered = push(push(pending, "second", "idle"), "second");
    expect(buffered.progress).toBe(idle.progress);
    expect(start(buffered, "second")).toMatchObject({
      expectedRunId: "second", active: false, progress: frame("second", "idle"), pending: null,
    });
  });

  it("discards the buffer after a rejected POST", () => {
    const pending = push(reduceSyncRun(initialSyncRun, { type: "pending", pending: true }), "first", "done");
    expect(reduceSyncRun(pending, { type: "pending", pending: false })).toEqual(initialSyncRun);
  });

  it("guards same-run HTTP successes and errors by revision without invalidating reads on rejected pushes", () => {
    const writing = push(first, "first", "writing");
    const poll = { type: "poll", syncing: true, progress: frame("first"), revision: first.revision } as const;
    const failure = { type: "pollError", revision: first.revision, error: "offline" } as const;
    expect(reduceSyncRun(writing, poll)).toBe(writing);
    expect(reduceSyncRun(writing, failure)).toBe(writing);
    const failed = reduceSyncRun(first, failure);
    expect(failed.pollError).toBe("offline");
    expect(reduceSyncRun(push(failed, "other"), poll)).toMatchObject({ pollError: null, progress: frame("first") });
    expect(push(failed, "first").pollError).toBeNull();
    const stopped = reduceSyncRun(first, { ...poll, syncing: false });
    expect(stopped).toMatchObject({ active: false, progress: { phase: "idle" } });
    expect(push(stopped, "first")).toBe(stopped);
  });

  it("never rewinds a running snapshot, even if the next poll began after the push", () => {
    const writing = push(first, "first", "writing");
    expect(push(writing, "first", "parsing")).toBe(writing);
    for (const progress of [frame("first"), { ...frame("first", "writing"), elapsed_ms: 1 }]) {
      expect(reduceSyncRun(writing, { type: "poll", syncing: true, progress, revision: writing.revision })).toBe(writing);
    }
    const parsing = push(first, "first");
    expect(reduceSyncRun(parsing, { type: "push", progress: { ...frame("first"), processed_sessions: 0 } })).toBe(parsing);
    expect(reduceSyncRun(writing, { type: "push", progress: { ...frame("first", "done"), elapsed_ms: 0 } }).active).toBe(false);
  });

  it("flags an uncorrelated empty stop and recovers on a matching response", () => {
    const missing = reduceSyncRun(first, { type: "poll", syncing: false, revision: first.revision, progress: null });
    expect(missing.active).toBe(true);
    expect(missing.pollError).not.toBeNull();
    expect(push(missing, "first").pollError).toBeNull();
  });

  it("keeps an unknown phase static while still polling and honors a payload error", () => {
    const run = push(first, "first", "unknown");
    expect(selectProgress({ syncing: run.active, progress: run.progress }, foreground))
      .toMatchObject({ terminal: false, running: true, animate: false, value: null });
    expect(reduceSyncRun(run, { type: "push", progress: { ...frame("first"), error: "read failed" } }).active).toBe(false);
  });
});
