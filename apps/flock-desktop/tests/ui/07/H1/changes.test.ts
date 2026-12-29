import { expect, it, vi } from "vitest";
import { createMutationGuard } from "../../../../src/features/assets/mutation/view";
import {
  integrationRequests, localPeer, reviewRequests, supportsSkip, writableTarget, type Change,
} from "../../../../src/features/harnesses/changes";
import { harnessMessages } from "../../../../src/features/harnesses/messages";
import { validList } from "../../../../src/features/harnesses/useHarnessList";
import { getHarnessLabel } from "../../../../src/harnesses";
import { getMessages } from "../../../../src/i18n";
import type { HarnessTarget, PeerProfile } from "../../../../src/types";
import { harness, peer } from "../../shared/data";

const list = [
  { ...harness, supports_gui: true, supports_cli: true },
  { ...harness, id: "claude", applied: false },
  { ...harness, id: "grok", installed: false },
  { ...harness, id: "dsh_desktop", applied: false },
  { ...harness, id: "qoder", phase2: true },
  { ...harness, id: "kimi", installed: false, applied: false },
  { ...harness, id: "pi", name: "Pi", installed: false, applied: false },
  { ...harness, id: "external:claude" },
];
const supportedTargets = [
  "antigravity", "dsh_desktop", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder", "kimi", "pi",
] as const;
const t = getMessages("en");
const enable = { action: "skip", id: harness.id, enabled: true } as const;
const draft = (change: Change, peers = [peer]) =>
  reviewRequests(change, list, peers, t, harnessMessages.en);

it("preserves an empty list but rejects duplicate IDs, missing flags and broken items", () => {
  expect(validList([])).toBe(true);
  expect(validList(list)).toBe(true);
  expect(validList([harness, harness])).toBe(false);
  expect(validList([{ ...harness, installed: undefined! }])).toBe(false);
  expect(validList([null!])).toBe(false);
});

it("never promotes a display alias, future integration or an external source to a write target", () => {
  const piAliases = ["pi-code", "pi_code", "pi-agent", "pi_agent", "pi-coding-agent", "pi_coding_agent"];
  for (const id of ["cloud", "remote", "all", "", "external:claude", "other-codex", "unknown", ...piAliases]) {
    expect(writableTarget({ ...harness, id })).toBeNull();
    expect(integrationRequests({ action: "applyHarness", id }, list)).toEqual([]);
  }
  expect(writableTarget({ ...harness, id: "pi" })).toBe("pi");
  for (const alias of piAliases) expect(getHarnessLabel(t, alias)).toBe("Pi");
  expect(writableTarget(list[4])).toBeNull();
  expect(supportsSkip(list[3])).toBe(false);
  expect(supportsSkip(list[5])).toBe(false);
  expect(supportsSkip(list[6])).toBe(false);
});

it("keeps all ten supported integration targets writable", () => {
  expect(supportedTargets).toHaveLength(10);
  expect(supportedTargets.map(id => writableTarget({ ...harness, id }))).toEqual(supportedTargets);
  const installed = supportedTargets.map(id => ({ ...harness, id, installed: true, applied: false }));
  expect(integrationRequests({ action: "applyHarness" }, installed)).toEqual(
    supportedTargets.map(target => ({ action: "applyHarness", target })),
  );
});

it.each([
  { action: "applyHarness", id: "claude", targets: ["claude"] },
  { action: "rollbackHarness", id: "grok", targets: ["grok"] },
  { action: "applyHarness", targets: ["chatgpt", "claude", "dsh_desktop"] },
  { action: "applyHarness", onlyNew: true, targets: ["claude", "dsh_desktop"] },
  { action: "rollbackHarness", targets: ["chatgpt", "grok"] },
] as const)("binds $action to the exact single or batch review $targets", async ({ targets, ...change }) => {
  const operation = vi.fn(async (target: HarnessTarget, dry_run: boolean) => ({
    target, dry_run, changed: true, diff_preview: "+ demo", message: target, needs_restart: false,
  }));
  const guard = createMutationGuard<PeerProfile>({ [change.action]: operation });
  const requests = draft(change);
  const cancelled = await guard.prepare(requests);
  guard.cancel();
  expect(await guard.confirm(cancelled!, requests)).toBeNull();
  expect(operation.mock.calls).toEqual(targets.map(id => [id, true]));
  operation.mockClear();

  const review = await guard.prepare(requests);
  const write = guard.confirm(review!, draft(change));
  expect(await guard.confirm(review!, requests)).toBeNull();
  expect((await write)?.status).toBe("succeeded");
  expect(operation.mock.calls).toEqual([
    ...targets.map(id => [id, true]), ...targets.map(id => [id, false]),
  ]);
});

it("invalidates a changed batch and does not submit a review with any preview error", async () => {
  const applyHarness = vi.fn(async (target: HarnessTarget, dry_run: boolean) => ({
    target, dry_run, changed: true, diff_preview: "+ demo", message: target, needs_restart: false,
  }));
  const guard = createMutationGuard<PeerProfile>({ applyHarness });
  const change = { action: "applyHarness" } as const;
  const requests = draft(change);
  const review = await guard.prepare(requests);
  expect(await guard.confirm(review!, integrationRequests(change, list.slice(1)))).toBeNull();
  applyHarness.mockRejectedValueOnce(new Error("no preview"));
  const failed = await guard.prepare(requests);
  expect(failed?.status).toBe("failed");
  expect(await guard.confirm(failed!, requests)).toBeNull();
  expect(applyHarness.mock.calls.every(([, dry]) => dry)).toBe(true);
});

it("a failed write keeps its own error and does not hide success or reapply unchanged entries", async () => {
  const applyHarness = vi.fn(async (target: HarnessTarget, dry_run: boolean) => {
    if (target === "claude" && !dry_run) throw new Error("read only");
    return { target, dry_run, changed: target !== "chatgpt", diff_preview: "+ config",
      message: "fixture", needs_restart: true };
  });
  const guard = createMutationGuard<PeerProfile>({ applyHarness });
  const requests = draft({ action: "applyHarness" });
  const review = await guard.prepare(requests);
  const result = await guard.confirm(review!, requests);
  expect(result?.status).toBe("partial");
  expect(result?.items.map(item => item.status)).toEqual(["unchanged", "failed", "succeeded"]);
  expect(result?.items[1].error).toBe("read only");
  expect(applyHarness.mock.calls.filter(([, dry]) => !dry)).toEqual([
    ["claude", false], ["dsh_desktop", false],
  ]);
});

it("requires a unique local peer, preferring the default peer if present", () => {
  const other = { ...peer, id: "another" };
  const main = { ...peer, id: "chatgpt" };
  expect(localPeer(harness, [peer, other])).toBeUndefined();
  expect(localPeer(harness, [peer, main])).toBe(main);
  expect(localPeer(harness, [{ ...main, endpoint: { kind: "remote", url: "fixture" } }])).toBeUndefined();
  expect(draft(enable, [])).toEqual([]);
  expect(draft({ ...enable, id: "kimi" }, [{ ...peer, harness_kind: "kimi" }])).toEqual([]);
});

it("binds auto-approval to an explicit risk confirmation and the full live profile", async () => {
  const confirm = vi.fn();
  const guard = createMutationGuard<PeerProfile>({ confirm });
  const requests = draft(enable);
  expect(requests).toMatchObject([{
    action: "confirm", operation: "enableSkipPermissions", target: "ChatGPT · observer",
    impact: expect.stringContaining(t.roster.skipPermissionsFlags.chatgpt!),
    params: { id: peer.id, permissions: { ...peer.permissions, skip_permissions: true } },
  }]);
  const first = await guard.prepare(requests);
  guard.cancel();
  expect(await guard.confirm(first!, requests)).toBeNull();
  for (const update of [
    { ...peer, id: "replacement" },
    { ...peer, permissions: { ...peer.permissions, can_initiate: false } },
    { ...peer, permissions: { ...peer.permissions, skip_permissions: true } },
  ]) {
    const review = await guard.prepare(requests);
    expect(await guard.confirm(review!, draft(enable, [update]))).toBeNull();
  }
  expect(confirm).not.toHaveBeenCalled();
  const last = await guard.prepare(requests);
  await guard.confirm(last!, draft(enable));
  expect(confirm).toHaveBeenCalledExactlyOnceWith(requests[0]);
  expect(confirm.mock.calls[0][0].params).not.toHaveProperty("online");
  expect(peer.permissions.skip_permissions).toBeUndefined();
});

it("restoring prompts and changing dispatch preserve unrelated permissions", () => {
  const allowed = { ...peer, permissions: { ...peer.permissions, skip_permissions: true } };
  expect(draft({ ...enable, enabled: false }, [allowed])).toMatchObject([
    { operation: harnessMessages.en.restore, params: { permissions: { ...peer.permissions, skip_permissions: false } } },
  ]);
  expect(draft({ action: "dispatch", id: harness.id, mode: "cli_only" }, [allowed])).toMatchObject([
    { operation: t.harnesses.dispatchModeLabel,
      params: { permissions: { ...allowed.permissions, dispatch_preference: "cli_only" } } },
  ]);
  expect(draft({ action: "dispatch", id: "claude", mode: "app_only" }, [
    { ...peer, harness_kind: "claude" },
  ])).toEqual([]);
});
