import { describe, expect, it, vi } from "vitest";
import {
  createMutationGuard, type MutationRequest, type MutationSnapshot,
} from "../../../../src/features/assets/mutation/model";
import type {
  AdoptMcpRequest, ApplyResult, AssetMutationResult, HarnessTarget,
} from "../../../../src/types";
import { batch, changedMcp, confirmations, interactions, mcp, races, skill } from "./cases";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function harness(target: HarnessTarget, dry_run: boolean, changed = true): ApplyResult {
  return { target, dry_run, changed, diff_preview: "fixture", message: target, needs_restart: changed };
}

function asset({ dry_run }: { dry_run: boolean }): AssetMutationResult {
  return {
    dry_run, message: "fixture",
    actions: [{ action: "write", harness: "claude", path: "fixture", summary: "copy", diff_preview: "+" }],
  };
}

const apply = { action: "applyHarness", target: "claude" } as const;
const rollback = { action: "rollbackHarness", target: "claude" } as const;
const adopt = { action: "adoptMcp", params: mcp } as const;
const targets = batch.targets.map((target) => ({ action: "applyHarness", target } as const));

describe("review identity and immutable wire parameters", () => {
  it("freezes nested data before the first await, sends only the flag differently", async () => {
    const draft = structuredClone(mcp);
    const pending = deferred<AssetMutationResult>();
    const adoptMcp = vi.fn(async (body: AdoptMcpRequest) => body.dry_run ? pending.promise : asset(body));
    const guard = createMutationGuard({ adoptMcp });
    const preparing = guard.prepare([{ action: "adoptMcp", params: draft }]);
    draft.enabled_peers.push("kimi");
    const body = adoptMcp.mock.calls[0][0];
    expect(Object.isFrozen(body)).toBe(true);
    expect(Object.isFrozen(body.enabled_peers)).toBe(true);
    expect(body).toEqual({ ...mcp, dry_run: true });
    pending.resolve(asset(body));
    const review = await preparing;
    expect(review?.status).toBe("ready");
    expect(Object.isFrozen(review?.items[0].preview)).toBe(true);
    const done = await guard.confirm(review!, [structuredClone(adopt)]);
    expect(done?.status).toBe("succeeded");
    expect(adoptMcp.mock.calls).toEqual([[{ ...mcp, dry_run: true }], [{ ...mcp, dry_run: false }]]);
  });

  it.each(changedMcp)("invalidates a changed $field even if edit notification was missed", async ({ patch }) => {
    const adoptMcp = vi.fn(async (body: AdoptMcpRequest) => asset(body));
    const guard = createMutationGuard({ adoptMcp });
    const review = await guard.prepare([adopt]);
    expect(await guard.confirm(review!, [{ ...adopt, params: { ...mcp, ...patch } }])).toBeNull();
    expect(guard.getSnapshot().status).toBe("idle");
    expect(await guard.confirm(review!, [adopt])).toBeNull();
    expect(adoptMcp).toHaveBeenCalledTimes(1);
  });

  it("binds action, ordered batch and individual target to the same review", async () => {
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => harness(target, dry));
    const guard = createMutationGuard({ applyHarness: run, rollbackHarness: run });
    for (const next of [[rollback], [targets[1]], targets]) {
      const review = await guard.prepare([apply]);
      expect(await guard.confirm(review!, next)).toBeNull();
    }
    const review = await guard.prepare(targets);
    expect(await guard.confirm(review!, [...targets].reverse())).toBeNull();
    expect(run.mock.calls.every(([, dry]) => dry)).toBe(true);
    const fresh = await guard.prepare([rollback]);
    expect((await guard.confirm(fresh!, [rollback]))?.status).toBe("succeeded");
    expect(run).toHaveBeenLastCalledWith("claude", false);
  });

  it("keeps Skill adoption and both rollback filters distinct, including explicit nulls", async () => {
    const execute = vi.fn(async (body: { dry_run: boolean }) => asset(body));
    const guard = createMutationGuard({ adoptSkill: execute, rollbackSkill: execute, rollbackMcp: execute });
    const requests: MutationRequest[] = [
      { action: "adoptSkill", params: skill },
      { action: "rollbackSkill", params: { skill_id: null } },
      { action: "rollbackMcp", params: { server_id: mcp.server_id, harness: "grok" } },
    ];
    for (const request of requests) {
      const review = await guard.prepare([request]);
      expect((await guard.confirm(review!, [request]))?.status).toBe("succeeded");
    }
    expect(execute.mock.calls).toEqual([
      [{ ...skill, dry_run: true }], [{ ...skill, dry_run: false }],
      [{ skill_id: null, dry_run: true }], [{ skill_id: null, dry_run: false }],
      [{ server_id: "sample-server", harness: "grok", dry_run: true }],
      [{ server_id: "sample-server", harness: "grok", dry_run: false }],
    ]);
  });
});

describe("supersession, cancellation and locks", () => {
  it.each(races)("ignores a superseded preview when $order", async ({ events, rejectOld }) => {
    const reads = { old: deferred<ApplyResult>(), latest: deferred<ApplyResult>() };
    const run = vi.fn(() => reads.old.promise).mockImplementationOnce(() => reads.old.promise)
      .mockImplementationOnce(() => reads.latest.promise);
    const guard = createMutationGuard({ applyHarness: run });
    const old = guard.prepare([apply]);
    const latest = guard.prepare([targets[1]]);
    for (const event of events) {
      if (event === "old" && rejectOld) reads.old.reject(new Error("stale"));
      else reads[event].resolve(harness(event === "old" ? "claude" : "grok", true));
      await (event === "old" ? old : latest);
    }
    expect(await old).toBeNull();
    expect(guard.getSnapshot()).toBe(await latest);
    expect(guard.getSnapshot().items[0].request).toEqual(targets[1]);
    expect(guard.getSnapshot().status).toBe("ready");
    expect(run).toHaveBeenCalledTimes(2);
  });

  it("invalidates an in-flight preview and stops subsequent reads after cancellation", async () => {
    const pending = deferred<ApplyResult>();
    const run = vi.fn(() => pending.promise);
    const guard = createMutationGuard({ applyHarness: run });
    const preview = guard.prepare(targets);
    const loading = guard.getSnapshot();
    expect(await guard.confirm(loading, targets)).toBeNull();
    expect(guard.cancel()).toBe(true);
    pending.resolve(harness("claude", true));
    expect(await preview).toBeNull();
    expect(run.mock.calls).toEqual([["claude", true]]);
    expect(guard.getSnapshot().status).toBe("idle");
  });

  it("discards a Skill preview after an edit or scope switch during the request", async () => {
    for (const reason of ["edit", "scope"]) {
      let active = true;
      const pending = deferred<AssetMutationResult>();
      const adoptSkill = vi.fn(() => pending.promise);
      const guard = createMutationGuard({ adoptSkill, isCurrent: () => active });
      const draft = structuredClone(skill);
      const request = { action: "adoptSkill", params: draft } as const;
      const preview = guard.prepare([request]);
      if (reason === "edit") {
        draft.source_harness = "claude";
        draft.take_over_harnesses.pop();
        guard.invalidate();
      } else {
        active = false;
      }
      pending.resolve(asset({ dry_run: true }));
      expect(await preview).toBeNull();
      expect(guard.getSnapshot().status).toBe("idle");
      expect(adoptSkill.mock.calls).toEqual([[{ ...skill, dry_run: true }]]);
    }
  });

  it("rejects an obsolete confirm even after an identical new preview", async () => {
    const applyHarness = vi.fn(async (target: HarnessTarget, dry: boolean) => harness(target, dry));
    const guard = createMutationGuard({ applyHarness });
    const old = await guard.prepare([apply]);
    const latest = await guard.prepare([apply]);
    expect(await guard.confirm(old!, [apply])).toBeNull();
    expect(guard.getSnapshot()).toBe(latest);
    expect(applyHarness).toHaveBeenCalledTimes(2);
  });

  it.each(interactions)("$name allows $writes actual writes", async ({ events, writes }) => {
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => harness(target, dry));
    const guard = createMutationGuard({ applyHarness: run });
    let review: MutationSnapshot | null = null;
    const pending = [];
    for (const event of events) {
      if (event === "prepare") review = await guard.prepare([apply]);
      else if (event === "confirm") pending.push(guard.confirm(review!, [apply]));
      else guard[event]();
    }
    await Promise.all(pending);
    expect(run.mock.calls.filter(([, dry]) => !dry)).toHaveLength(writes);
    expect(await guard.confirm(review!, [apply])).toBeNull();
  });

  it("locks synchronously, prevents replacement while writing and stops at disposed scope", async () => {
    const pending = deferred<ApplyResult>();
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => dry ? harness(target, dry) : pending.promise);
    const guard = createMutationGuard({ applyHarness: run });
    const changed = vi.fn();
    const unsubscribe = guard.subscribe(changed);
    const review = await guard.prepare(targets);
    expect(guard.getSnapshot()).toBe(review);
    const writing = guard.confirm(review!, targets);
    expect(guard.getSnapshot().status).toBe("writing");
    expect(guard.cancel()).toBe(false);
    expect(await guard.prepare([apply])).toBeNull();
    expect(await guard.confirm(review!, targets)).toBeNull();
    expect(changed).toHaveBeenCalledTimes(3);
    unsubscribe();
    guard.dispose();
    pending.resolve(harness("claude", false));
    expect(await writing).toBeNull();
    expect(run.mock.calls.filter(([, dry]) => !dry)).toEqual([["claude", false]]);
    expect(await guard.prepare(targets)).toBeNull();
    expect(guard.getSnapshot().status).toBe("idle");
  });
});

describe("batch diagnostics and explicit confirmation", () => {
  it("preserves individual outcomes after a write failure and never replays successes", async () => {
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => {
      if (!dry && target === batch.failure) throw new Error(batch.diagnostic);
      return harness(target, dry);
    });
    const guard = createMutationGuard({ applyHarness: run });
    const review = await guard.prepare(targets);
    const done = await guard.confirm(review!, targets);
    expect(done?.status).toBe("partial");
    expect(done?.items.map((item) => item.status)).toEqual(batch.partial);
    expect(done?.items[1]).toMatchObject({ request: targets[1], error: batch.diagnostic });
    expect(done?.items[2].result).toEqual(harness("kimi", false));
    expect(done?.items[3].result).toEqual(harness("pi", false));
    expect(await guard.confirm(review!, targets)).toBeNull();
    expect(run).toHaveBeenCalledTimes(8);
  });

  it("skips unchanged targets and prevents confirming a no-op", async () => {
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => harness(target, dry, target !== "grok"));
    const guard = createMutationGuard({ applyHarness: run });
    const review = await guard.prepare(targets);
    const done = await guard.confirm(review!, targets);
    expect(done?.items.map((item) => item.status)).toEqual(batch.unchanged);
    const unchanged = await guard.prepare([targets[1]]);
    expect(unchanged?.status).toBe("unchanged");
    expect(await guard.confirm(unchanged!, [targets[1]])).toBeNull();
    expect(run.mock.calls.filter(([, dry]) => !dry)).toEqual([
      ["claude", false], ["kimi", false], ["pi", false],
    ]);
  });

  it("blocks a batch with any failed preview, mismatched response or duplicate target", async () => {
    const run = vi.fn(async (target: HarnessTarget, dry: boolean) => {
      if (target === "grok") throw new Error(batch.diagnostic);
      if (target === "kimi") return harness(target, !dry);
      return harness(target, dry);
    });
    const guard = createMutationGuard({ applyHarness: run });
    for (const requests of [targets, [apply, apply], [targets[2]]]) {
      const review = await guard.prepare(requests);
      expect(review?.status).toBe("failed");
      expect(await guard.confirm(review!, requests)).toBeNull();
    }
    expect(run.mock.calls.every(([, dry]) => dry)).toBe(true);
  });

  it("blocks a different Harness target, damaged action details and unbound callbacks", async () => {
    const rollbackHarness = vi.fn(async () => harness("grok", true));
    const adoptMcp = vi.fn(async () => ({
      ...asset({ dry_run: true }), actions: [null],
    } as unknown as AssetMutationResult));
    const guard = createMutationGuard({ rollbackHarness, adoptMcp });
    for (const request of [rollback, adopt, apply]) {
      const invalid = await guard.prepare([request]);
      expect(invalid?.status).toBe("failed");
      expect(await guard.confirm(invalid!, [request])).toBeNull();
    }
    expect(rollbackHarness).toHaveBeenCalledExactlyOnceWith("claude", true);
    expect(adoptMcp).toHaveBeenCalledExactlyOnceWith({ ...mcp, dry_run: true });
  });

  it("previews all rollback targets before any write and reports each failed target", async () => {
    const rollbackHarness = vi.fn(async (target: HarnessTarget, dry: boolean) => {
      if (!dry) throw new Error(target);
      return harness(target, dry);
    });
    const guard = createMutationGuard({ rollbackHarness });
    const requests = batch.targets.map((target) => ({ action: "rollbackHarness", target } as const));
    const review = await guard.prepare(requests);
    const result = await guard.confirm(review!, requests);
    expect(result?.status).toBe("failed");
    expect(result?.items.map((item) => item.error)).toEqual(batch.targets);
    expect(rollbackHarness.mock.calls).toEqual([
      ["claude", true], ["grok", true], ["kimi", true], ["pi", true],
      ["claude", false], ["grok", false], ["kimi", false], ["pi", false],
    ]);
  });

  it.each(confirmations)("requires explicit confirmation of $operation", async (details) => {
    const execute = vi.fn();
    const guard = createMutationGuard({ confirm: execute });
    const request = { action: "confirm", ...details, params: { id: details.target } } as const;
    const first = await guard.prepare([request]);
    guard.cancel();
    expect(await guard.confirm(first!, [request])).toBeNull();
    const invalid = await guard.prepare([{ ...request, impact: " " }]);
    expect(invalid?.status).toBe("failed");
    expect(execute).not.toHaveBeenCalled();
    const review = await guard.prepare([request]);
    expect(review?.items[0].request).toEqual(request);
    await Promise.all([guard.confirm(review!, [request]), guard.confirm(review!, [request])]);
    expect(execute).toHaveBeenCalledExactlyOnceWith(request);
  });

  it("never dispatches an old scope or automatically retries an ambiguous write failure", async () => {
    let active = true;
    const confirm = vi.fn(async () => { throw new Error("fixture: connection lost"); });
    const guard = createMutationGuard({ confirm, isCurrent: () => active });
    const request = { action: "confirm", ...confirmations[0], params: {} } as const;
    const review = await guard.prepare([request]);
    active = false;
    expect((await guard.confirm(review!, [request]))?.status).toBe("failed");
    expect(confirm).not.toHaveBeenCalled();
    active = true;
    expect(await guard.confirm(review!, [request])).toBeNull();
    const fresh = await guard.prepare([request]);
    const done = await guard.confirm(fresh!, [request]);
    expect(done?.status).toBe("failed");
    expect(done?.items[0].error).toBe("fixture: connection lost");
    expect(await guard.confirm(fresh!, [request])).toBeNull();
    expect(confirm).toHaveBeenCalledTimes(1);
  });
});
