import { expect, test, vi } from "vitest";
import { createReporter } from "../../../../src/runtime/diagnostics";

test("only typed failures and frame positions cross the reporting boundary", async () => {
  const send = vi.fn(async () => { throw new Error("offline"); });
  const report = createReporter(send);
  const error = new TypeError("private paragraph");
  error.stack = "TypeError: private paragraph\n    at render (ignored:21:15)\n    at frame (ignored:19:8)";
  report("render", error);
  report("rejection", "private paragraph");
  report("request", error, 503);
  await Promise.resolve();
  expect(send).toHaveBeenCalledTimes(3);
  expect(send).toHaveBeenCalledWith({kind:"render",category:"TypeError",frames:[[21,15],[19,8]]});
  expect(send).toHaveBeenCalledWith(expect.objectContaining({kind:"request",category:"Http",status:503}));
  expect(JSON.stringify(send.mock.calls)).not.toContain("private paragraph");
});

test("reporting is bounded even if transport throws synchronously", () => {
  const send = vi.fn(() => { throw new Error("offline"); });
  const report = createReporter(send);
  for (let n = 0; n < 100; n++) report("window", new Error("offline"));
  expect(send).toHaveBeenCalledTimes(10);
});

import { createTimelineReader, type TimelinePage, type TimelineEntry } from "../../../../src/features/logs/model/timeline";

const row = (seq: number, time = seq, source = "daemon"): TimelineEntry => ({
  seq, id: String(seq), timestamp_ms: time, source, level: "ERROR", component: "hub",
  pid: 1, message: "same", exit_code: null, error: null, correlation: null,
});
const page = (entries: TimelineEntry[], cursor: number, has_more = false, generation = 1): TimelinePage =>
  ({ entries, cursor, has_more, generation });

test("reconnect drains every sequence page without moving the history boundary", async () => {
  const read = vi.fn()
    .mockResolvedValueOnce(page([row(4),row(3)],4,true))
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce(page([row(4),row(5,1)],5,true))
    .mockResolvedValueOnce(page([row(6,4)],6))
    .mockResolvedValueOnce(page([row(2),row(1)],6));
  const reader = createTimelineReader(read,vi.fn());
  await reader.refresh();
  await reader.refresh();
  expect(reader.state.failed).toBe(true);
  await reader.refresh();
  await reader.older();
  expect(read.mock.calls.map(([q]) => q)).toEqual([
    {},{after_seq:4},{after_seq:4},{after_seq:5},{before_ms:3,before_seq:3},
  ]);
  expect(reader.state.entries.map(e => e.seq)).toEqual([6,4,3,2,5,1]);
  expect(reader.state.failed).toBe(false);
});

test("clear invalidates outstanding pages and a remote generation change reloads history", async () => {
  let finish!: (value:TimelinePage) => void;
  const read = vi.fn()
    .mockReturnValueOnce(new Promise(resolve => { finish = resolve; }))
    .mockResolvedValueOnce(page([row(3,3,"command")],3,false,2))
    .mockResolvedValueOnce(page([],3,false,3))
    .mockResolvedValueOnce(page([],3,false,3));
  const reader = createTimelineReader(read,vi.fn());
  const stale = reader.refresh();
  await reader.clear(async () => {});
  finish(page([row(2)],2));
  await stale;
  expect(reader.state.entries.map(e => e.seq)).toEqual([3]);
  await reader.refresh();
  expect(reader.state.entries).toEqual([]);
  expect(read).toHaveBeenLastCalledWith({});
});

test("an open reader removes expired events while preserving command history", async () => {
  const reader = createTimelineReader(vi.fn()
    .mockResolvedValueOnce(page([row(3),row(2),row(1,1,"command")],3))
    .mockResolvedValueOnce({...page([row(4)],4), oldest_diagnostic:3, oldest_command:1}),vi.fn());
  await reader.refresh();
  await reader.refresh();
  expect(reader.state.entries.map(e=>e.seq)).toEqual([4,3,1]);
});
