import { expect, it, vi } from "vitest";
import { getMessages } from "../../../../src/i18n";
import { assertMessageParity } from "../../../../src/runtime";
import { skillMessages } from "../../../../src/features/skills/messages";
import {
  adoptSkill, createSkillGuard, editSkill, skillRequests, switchPeer, type SkillDraft,
} from "../../../../src/features/skills/model/changes";
import { checkContent, checkOverview } from "../../../../src/features/skills/model/data";
import { group, mutation, overview, skill } from "./cases";

const s = getMessages("en").skills;
const m = skillMessages.en;
const requests = (draft: SkillDraft) => skillRequests(draft, s, m);

function setup(isCurrent = () => true) {
  const client = {
    adoptSkill: vi.fn(async (body: { dry_run: boolean }) => mutation(body)),
    rollbackSkill: vi.fn(async (body: { dry_run: boolean }) => mutation(body)),
    deleteSkill: vi.fn(async (id: string) => ({ id, deleted: true })),
    upsertSkill: vi.fn(async () => skill),
    setSkillPeers: vi.fn(async () => skill),
    importSkill: vi.fn(async () => skill),
  };
  const guard = createSkillGuard(client, isCurrent, () => m.invalid);
  return { client, guard };
}

const writes = [
  [{ kind: "edit", id: " alpha ", peers: ["claude"], content: "  # Draft\n" },
    "upsertSkill", [{ id: "alpha", content: "  # Draft\n", enabled_peers: ["claude"] }]],
  [{ kind: "import", id: " ", path: " /mock/alpha.zip ", peers: [] },
    "importSkill", [{ id: null, source_path: "/mock/alpha.zip", enabled_peers: [] }]],
  [{ kind: "import", id: " alpha ", path: "/mock/directory", peers: ["grok"] },
    "importSkill", [{ id: "alpha", source_path: "/mock/directory", enabled_peers: ["grok"] }]],
  [switchPeer(skill, "grok"), "setSkillPeers", ["alpha", ["claude", "grok"]]],
  [{ kind: "delete", id: "alpha" }, "deleteSkill", ["alpha"]],
] satisfies [SkillDraft, "upsertSkill" | "importSkill" | "setSkillPeers" | "deleteSkill", unknown[]][];

it.each(writes)("cancels %j with zero writes and submits only the frozen payload once", async (draft, operation, args) => {
  const { client, guard } = setup();
  const current = requests(draft);
  const first = await guard.prepare(current);
  expect(first?.status).toBe("ready");
  guard.cancel();
  expect(await guard.confirm(first!, current)).toBeNull();
  for (const call of Object.values(client)) expect(call).not.toHaveBeenCalled();
  const review = await guard.prepare(current);
  const results = await Promise.all([guard.confirm(review!, current), guard.confirm(review!, current)]);
  expect(results.map(item => item?.status)).toEqual(["succeeded", undefined]);
  expect(client[operation].mock.calls).toEqual([args]);
});

it.each(["alpha", null])("binds rollback to the original scope %s and never retries", async id => {
  const { guard, client } = setup();
  const current = requests({ kind: "rollback", id });
  const first = await guard.prepare(current);
  guard.cancel();
  expect(await guard.confirm(first!, current)).toBeNull();
  const ready = await guard.prepare(current);
  await Promise.all([guard.confirm(ready!, current), guard.confirm(ready!, current)]);
  expect(client.rollbackSkill.mock.calls).toEqual([true, true, false].map(dry_run => [{ skill_id: id, dry_run }]));
});

it("does not promote empty or stale rollback previews to writes", async () => {
  const { guard, client } = setup();
  const current = requests({ kind: "rollback", id: null });
  client.rollbackSkill.mockResolvedValueOnce({ dry_run: true, message: "Nothing to restore", actions: [] });
  const empty = await guard.prepare(current);
  expect(empty?.status).toBe("unchanged");
  expect(await guard.confirm(empty!, current)).toBeNull();
  const ready = await guard.prepare(current);
  expect(await guard.confirm(ready!, requests({ kind: "rollback", id: skill.id }))).toBeNull();
  expect(client.rollbackSkill.mock.calls.every(([body]) => body.dry_run)).toBe(true);
});

it("never writes after cancellation of a late adoption preview", async () => {
  const { guard, client } = setup();
  let finish!: () => void;
  client.adoptSkill.mockImplementationOnce(body => new Promise(resolve => {
    finish = () => resolve(mutation(body));
  }));
  const late = guard.prepare(requests(adoptSkill(group)));
  guard.cancel();
  finish();
  expect(await late).toBeNull();
  expect(guard.getSnapshot().status).toBe("idle");
  expect(client.adoptSkill).toHaveBeenCalledTimes(1);
  expect(client.adoptSkill.mock.calls[0][0].dry_run).toBe(true);
});

it("discards edited adoption parameters and submits the exact fresh source, peers and targets", async () => {
  const { guard, client } = setup();
  const draft = adoptSkill(group);
  if (draft.kind !== "adopt") throw new Error("expected adoption");
  expect(draft).toMatchObject({ source: "claude", peers: ["claude"], targets: ["claude"] });
  const extra = { ...group.instances[0], path: "/mock/second/beta", harness: "kimi" };
  const original = { ...draft, group: { ...group, instances: [...group.instances, extra] } };
  for (const patch of [{ source: "custom:Atlas" }, { peers: ["kimi"] }, { targets: ["kimi"] }]) {
    const ready = await guard.prepare(requests(original));
    expect(await guard.confirm(ready!, requests({ ...original, ...patch }))).toBeNull();
  }
  expect(client.adoptSkill.mock.calls.every(([body]) => body.dry_run)).toBe(true);
  const current = requests({ ...original, source: "custom:Atlas", targets: ["kimi"] });
  const ready = await guard.prepare(current);
  await guard.confirm(ready!, current);
  expect(client.adoptSkill.mock.calls.slice(-2)).toEqual([true, false].map(dry_run => [{
    skill_id: "beta", source_harness: "custom:Atlas", take_over_harnesses: ["kimi"],
    enabled_peers: ["claude"], dry_run,
  }]));

  const piExtra = { ...group.instances[0], path: "/mock/pi/beta", harness: "pi" };
  const piCurrent = requests({
    ...draft, group: { ...group, instances: [...group.instances, piExtra] },
    source: "pi", targets: ["pi"],
  });
  const piReady = await guard.prepare(piCurrent);
  await guard.confirm(piReady!, piCurrent);
  expect(client.adoptSkill.mock.calls.slice(-2)).toEqual([true, false].map(dry_run => [{
    skill_id: "beta", source_harness: "pi", take_over_harnesses: ["pi"],
    enabled_peers: ["claude"], dry_run,
  }]));
});

it("rejects ambiguous, locked or implicitly expanded takeover scopes", () => {
  const draft = adoptSkill(group);
  if (draft.kind !== "adopt") throw new Error("expected adoption");
  for (const patch of [
    { peers: [] }, { targets: [] }, { targets: ["custom:Atlas"] }, { targets: ["grok"] }, { source: "grok" },
    { group: { ...group, locked: true } },
    { group: { ...group, instances: [...group.instances, { ...group.instances[0], path: "/mock/copy" }] } },
  ]) expect(requests({ ...draft, ...patch })).toEqual([]);
  const readOnly = adoptSkill({ ...group, instances: [group.instances[1]] });
  expect(requests(readOnly)[0]).toMatchObject({ params: { source_harness: "custom:Atlas", take_over_harnesses: [] } });
});

it("requires a matching editor read and refuses blank fields", () => {
  expect(requests(editSkill())).toEqual([]);
  expect(requests(editSkill(skill))).toEqual([]);
  expect(requests({ kind: "edit", id: skill.id, content: " ", peers: [] })).toEqual([]);
  expect(requests({ kind: "import", id: skill.id, path: " ", peers: [] })).toEqual([]);
  expect(() => checkContent({ id: "another", content: "late" }, skill.id, m.invalid)).toThrow(m.invalid);
  expect(checkContent({ id: skill.id, content: "# current" }, skill.id, m.invalid)).toBe("# current");
});

it("distinguishes real empty and mixed snapshots from malformed or duplicate rows", () => {
  assertMessageParity(skillMessages["zh-CN"], m);
  const empty = { managed: [], discovered: [] };
  expect(checkOverview(empty, m.invalid)).toBe(empty);
  expect(checkOverview(overview, m.invalid)).toBe(overview);
  for (const data of [
    { ...overview, managed: [skill, skill] }, { ...overview, discovered: null },
    { ...overview, managed: [{ ...skill, enabled_peers: 3 }] },
    { ...overview, discovered: [{ ...group, instances: [null] }] },
  ]) expect(() => checkOverview(data as typeof overview, m.invalid)).toThrow(m.invalid);
});

it("rejects writes on disconnect and reports mismatched IDs and failed deletion", async () => {
  let online = true;
  const { client, guard } = setup(() => online);
  const current = requests({ kind: "delete", id: skill.id });
  const ready = await guard.prepare(current);
  online = false;
  expect((await guard.confirm(ready!, current))?.status).toBe("failed");
  expect(client.deleteSkill).not.toHaveBeenCalled();
  online = true;
  client.deleteSkill.mockResolvedValueOnce({ id: skill.id, deleted: false });
  client.upsertSkill.mockResolvedValueOnce({ ...skill, id: "other" });
  for (const next of [current, requests(writes[0][0])]) {
    const review = await guard.prepare(next);
    expect((await guard.confirm(review!, next))?.items[0]).toMatchObject({ status: "failed", error: m.invalid });
  }
});

it("reports an inferred import ID only after a validated, confirmed write", async () => {
  const { client } = setup();
  const imported = vi.fn();
  const guard = createSkillGuard(client, () => true, () => m.invalid, imported);
  const current = requests({ kind: "import", path: "/mock/archive.zip", id: "", peers: [] });
  const first = await guard.prepare(current);
  guard.cancel();
  expect(await guard.confirm(first!, current)).toBeNull();
  expect(imported).not.toHaveBeenCalled();
  const second = await guard.prepare(current);
  await guard.confirm(second!, current);
  expect(imported).toHaveBeenCalledExactlyOnceWith(skill.id);
});
