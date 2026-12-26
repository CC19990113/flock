import { describe, expect, it, vi } from "vitest";
import { adoptionRequest, changeAdoption, initialAdoption } from "../../../../src/features/mcp/model/adoption";
import { createMcpGuard } from "../../../../src/features/mcp/model/operations";
import { group, initial, result, server } from "./cases";

function setup() {
  let active = true;
  const ops = {
    adoptMcp: vi.fn(async ({ dry_run }: { dry_run: boolean }) => result(dry_run)),
    deleteMcpServer: vi.fn(async (id: string) => ({ id, deleted: true })),
    upsertMcpServer: vi.fn(async () => server.server),
    setMcpServerPeers: vi.fn(async () => server.server),
  };
  const guard = createMcpGuard(ops, () => active, () => "invalid result");
  return { guard, ops, disconnect: () => { active = false; } };
}

const request = () => adoptionRequest(group, initial)!;

describe("M1 adoption", () => {
  it("keeps external sources selectable without granting them peer or takeover rights", () => {
    expect(initialAdoption(group)).toEqual(initial);
    expect(adoptionRequest(group, { ...initial, source_harness: "custom:remote" })).toBeTruthy();
    expect(adoptionRequest(group, { ...initial, take_over_harnesses: ["custom:remote"] })).toBeNull();
    expect(adoptionRequest(group, { ...initial, source_harness: "gone" })).toBeNull();
    expect(adoptionRequest({ ...group, locked: true }, initial)).toBeNull();
    expect(adoptionRequest(group, { ...initial, server_id: "other" })).toBeNull();
  });

  it("rejects ambiguous same-harness paths and selections with implicit defaults", () => {
    const duplicate = { ...group.instances[0], config_path: "/mock/other" };
    expect(adoptionRequest({ ...group, instances: [...group.instances, duplicate] }, initial)).toBeNull();
    expect(adoptionRequest(group, { ...initial, take_over_harnesses: [] })).toBeNull();
    expect(adoptionRequest(group, { ...initial, enabled_peers: [] })).toBeNull();
    const readonly = { ...group, instances: [group.instances[2]] };
    expect(adoptionRequest(readonly, initialAdoption(readonly))).toBeTruthy();
  });

  it.each([
    { source_harness: "custom:remote" },
    { enabled_peers: ["claude"] },
    { take_over_harnesses: ["antigravity"] },
  ])("invalidates on edit even if the draft is restored %j", async patch => {
    const { guard, ops } = setup();
    const review = (await guard.prepare([request()]))!;
    expect(review.status).toBe("ready");
    const next = changeAdoption(guard, initial, patch)!;
    expect(guard.getSnapshot().status).toBe("idle");
    expect(changeAdoption(guard, next, initial)).toEqual(initial);
    expect(await guard.confirm(review, [request()])).toBeNull();
    expect(ops.adoptMcp).toHaveBeenCalledTimes(1);
  });

  it("drops late dry runs and cancelled reviews without writing", async () => {
    const { guard, ops } = setup();
    let release!: () => void;
    ops.adoptMcp.mockImplementationOnce(() => new Promise(resolve => {
      release = () => resolve(result(true, "late"));
    }));
    const pending = guard.prepare([request()]);
    const draft = changeAdoption(guard, initial, { source_harness: "custom:remote" })!;
    const current = (await guard.prepare([adoptionRequest(group, draft)!]))!;
    release();
    expect(await pending).toBeNull();
    expect(guard.getSnapshot()).toBe(current);
    guard.cancel();
    expect(await guard.confirm(current, [adoptionRequest(group, draft)!])).toBeNull();
    expect(ops.adoptMcp.mock.calls.every(([arg]) => arg.dry_run)).toBe(true);
  });

  it("submits the reviewed payload exactly once and rejects changes while writing", async () => {
    const { guard, ops } = setup();
    const review = (await guard.prepare([request()]))!;
    const written = guard.confirm(review, [request()]);
    expect(changeAdoption(guard, initial, { enabled_peers: [] })).toBeNull();
    expect(await guard.confirm(review, [request()])).toBeNull();
    expect((await written)?.status).toBe("succeeded");
    expect(ops.adoptMcp.mock.calls).toEqual([[{ ...initial, dry_run: true }], [{ ...initial, dry_run: false }]]);
  });

  it("rejects stale connections and mismatched drafts", async () => {
    const { guard, ops, disconnect } = setup();
    const first = (await guard.prepare([request()]))!;
    expect(await guard.confirm(first, [adoptionRequest(group, { ...initial, source_harness: "antigravity" })!])).toBeNull();
    const second = (await guard.prepare([request()]))!;
    disconnect();
    expect((await guard.confirm(second, [request()]))?.status).toBe("failed");
    expect(ops.adoptMcp.mock.calls.every(([arg]) => arg.dry_run)).toBe(true);
  });

  it("surfaces preview and write failures and never retries a write", async () => {
    const { guard, ops } = setup();
    ops.adoptMcp.mockRejectedValueOnce(new Error("scan failed"));
    expect((await guard.prepare([request()]))?.items[0].error).toBe("scan failed");
    const review = (await guard.prepare([request()]))!;
    ops.adoptMcp.mockRejectedValueOnce(new Error("write failed"));
    expect((await guard.confirm(review, [request()]))?.items[0].error).toBe("write failed");
    expect(await guard.confirm(review, [request()])).toBeNull();
    expect(ops.adoptMcp.mock.calls).toHaveLength(3);
  });
});

it("checks the delete acknowledgement and does not execute on cancel", async () => {
  const { guard, ops } = setup();
  const req = { action: "confirm", operation: "deleteMcp", target: "atlas",
    impact: "Restore backups", params: { kind: "delete", id: "atlas" } } as const;
  await guard.prepare([req]);
  guard.cancel();
  expect(ops.deleteMcpServer).not.toHaveBeenCalled();
  const review = (await guard.prepare([req]))!;
  ops.deleteMcpServer.mockResolvedValueOnce({ deleted: false, id: "atlas" });
  expect((await guard.confirm(review, [req]))?.items[0].error).toBe("invalid result");
  expect(ops.deleteMcpServer).toHaveBeenCalledExactlyOnceWith("atlas");
});

it("confirms peer changes exactly once and blocks a second command until the write finishes", async () => {
  const { guard, ops } = setup();
  const change = { action: "confirm" as const, operation: "Access", target: server.server.id,
    impact: "Only Claude", params: { kind: "peers" as const, id: server.server.id, peers: ["claude"] } };
  const review = (await guard.prepare([change]))!;
  expect(ops.setMcpServerPeers).not.toHaveBeenCalled();
  const apply = guard.confirm(review, [change]);
  expect(await guard.prepare([request()])).toBeNull();
  expect((await apply)?.status).toBe("succeeded");
  expect(ops.setMcpServerPeers).toHaveBeenCalledExactlyOnceWith(server.server.id, ["claude"]);
  expect(ops.adoptMcp).not.toHaveBeenCalled();
});

it("saves only the frozen reviewed draft and rejects an acknowledgement for a different ID", async () => {
  const { guard, ops } = setup();
  const payload = structuredClone(server.server);
  const req = { action: "confirm", operation: "Save", target: payload.id, impact: "Reconnect",
    params: { kind: "save", payload } } as const;
  const first = (await guard.prepare([req]))!;
  payload.description = "corrected";
  expect(await guard.confirm(first, [req])).toBeNull();
  expect(ops.upsertMcpServer).not.toHaveBeenCalled();
  const next = (await guard.prepare([req]))!;
  ops.upsertMcpServer.mockResolvedValueOnce({ ...server.server, id: "other" });
  expect((await guard.confirm(next, [req]))?.status).toBe("failed");
  expect(ops.upsertMcpServer).toHaveBeenCalledExactlyOnceWith(payload);
});
