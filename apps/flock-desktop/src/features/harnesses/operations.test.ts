import { expect, it, vi } from "vitest";
import { createReadGate } from "./reads";

it("forces a fresh read after a write, ignoring an older result that arrives last", async () => {
  const gate = createReadGate();
  let finish!: (value: string) => void;
  const slow = new Promise<string>(resolve => { finish = resolve; });
  const publish = vi.fn();
  const a = gate.read(() => slow, publish);
  await Promise.resolve();
  await gate.read(async () => "after write", publish, true);
  finish("before write");
  await a;
  expect(publish.mock.calls).toEqual([["after write"]]);
});

it("retires outstanding diagnostic errors after close and reopens immediately", async () => {
  const gate = createReadGate();
  const publish = vi.fn();
  const fail = vi.fn();
  let reject!: (err: Error) => void;
  const old = gate.read(() => new Promise<string>((_, no) => { reject = no; }), publish, false, fail);
  await Promise.resolve();
  gate.invalidate();
  await gate.read(async () => "current", publish);
  reject(new Error("stale"));
  await old;
  expect(fail).not.toHaveBeenCalled();
  expect(publish.mock.calls).toEqual([["current"]]);
});

it("deduplicates ordinary reads and releases the gate on failure", async () => {
  const gate = createReadGate();
  const fail = vi.fn();
  const load = vi.fn(async () => { throw new Error("offline"); });
  const first = gate.read(load, vi.fn(), false, fail);
  expect(gate.read(load, vi.fn())).toBe(first);
  await first;
  expect(load).toHaveBeenCalledOnce();
  expect(fail).toHaveBeenCalledOnce();
  expect(gate.busy).toBe(false);
});
