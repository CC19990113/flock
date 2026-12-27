import { describe, expect, expectTypeOf, it } from "vitest";
import {
  selectAssetRows,
  type AssetFilter,
  type AssetSnapshot,
} from "../../../../src/features/assets/catalog/model";
import { harnessCases, harnesses, mcp, mcpCases, skillCases, skills } from "./cases";

const harnessSnapshot = { kind: "harness", harnesses } as const;
const mcpSnapshot = { kind: "mcp", overview: mcp, harnesses } as const;
const skillSnapshot = { kind: "skill", overview: skills } as const;

describe("selectAssetRows", () => {
  for (const [snapshot, cases] of [
    [harnessSnapshot, harnessCases],
    [mcpSnapshot, mcpCases],
    [skillSnapshot, skillCases],
  ] as const) {
    for (const [filter, ids] of cases) {
      it(`${snapshot.kind} matches ${JSON.stringify(filter)}`, () => {
        expect(selectAssetRows(snapshot, filter).map(row => row.id)).toEqual(ids);
      });
    }
  }

  it("keeps running, installation and applied state independent of management", () => {
    const rows = selectAssetRows(harnessSnapshot);
    expect(rows.find(row => row.id === "legacy")).toMatchObject({
      installed: false, running: true, applied: false,
    });
    expect(rows.find(row => row.id === "configured")).toMatchObject({
      installed: false, running: false, applied: true,
    });
    expect(rows.every(row => row.managed === undefined)).toBe(true);
    const [skill] = selectAssetRows(skillSnapshot, { status: "managed" });
    expect(skill.applied).toBeUndefined();
    expect(skill.installed).toBeUndefined();
    expect(skill.running).toBeUndefined();
  });

  it("does not accept presentation preferences or change membership with them", () => {
    expectTypeOf<Extract<keyof AssetFilter | keyof AssetSnapshot, "style" | "uiStyle">>().toBeNever();
    for (const uiStyle of ["graphite", "instrument", "ledger"]) {
      // Extra properties from a caller's wider state must not affect selection.
      const state = { uiStyle, query: "atlas", status: "unmanaged" } as const;
      for (const snapshot of [mcpSnapshot, skillSnapshot]) {
        const rows = selectAssetRows(snapshot, state);
        expect(rows).toMatchObject([{ id: "atlas", managed: false, conflict: true }]);
      }
      expect(selectAssetRows(harnessSnapshot, { ...state, query: "runner", status: "applied" })
        .map(row => row.id)).toEqual(["gui"]);
    }
  });

  it("keeps the entire original group when only one external instance matches", () => {
    const [server] = selectAssetRows(mcpSnapshot, { query: "custom:地图源" });
    const [skill] = selectAssetRows(skillSnapshot, { query: "custom:团队" });
    expect(server.data).toBe(mcp.discovered[0]);
    expect(skill.data).toBe(skills.discovered[0]);
    expect(mcp.discovered[0].instances.map(item => item.harness))
      .toEqual(["external:claude-desktop", "custom:地图源"]);
    expect(skills.discovered[0].instances.map(item => item.harness))
      .toEqual(["external:linked-lib", "custom:团队"]);
  });

  it("uses the reported conflict flag independently of source count, lock and summary", () => {
    const snapshot = structuredClone(skillSnapshot);
    snapshot.overview.discovered[0].has_conflict = false;
    expect(selectAssetRows(snapshot, { status: "conflict" })).toEqual([]);
    expect(selectAssetRows(snapshot, { query: "custom:团队" }))
      .toMatchObject([{ id: "atlas", managed: false, conflict: false }]);
    snapshot.overview.discovered[0].locked = true;
    snapshot.overview.discovered[0].has_conflict = true;
    expect(selectAssetRows(snapshot, { status: "conflict" }))
      .toMatchObject([{ id: "atlas", conflict: true }]);
  });

  it("keeps identities stable across filtering and separates same-ID rows", () => {
    const all = [...selectAssetRows(mcpSnapshot), ...selectAssetRows(skillSnapshot)];
    expect(new Set(all.map(row => row.key)).size).toBe(all.length);
    for (const snapshot of [mcpSnapshot, skillSnapshot]) {
      const [conflict] = selectAssetRows(snapshot, { status: "conflict" });
      expect(conflict.key).toBe(all.find(row => row.data === conflict.data)?.key);
    }
  });

  it("keeps the locked gateway managed, preserving applied and external source IDs", () => {
    const before = structuredClone(mcpSnapshot);
    const [gateway] = selectAssetRows(mcpSnapshot, { query: "EXTERNAL:Cursor" });
    expect(gateway).toMatchObject({
      kind: "gateway", managed: true, sources: ["gui", "configured", "external:cursor"],
    });
    expect(gateway.data).toBe(mcp.discovered[1]);
    expect(selectAssetRows(mcpSnapshot, { query: "gateway.test", status: "unmanaged" })).toEqual([]);
    expect(mcpSnapshot).toEqual(before);
  });

  it("shows a gateway for applied harnesses alone, never for an empty snapshot", () => {
    const empty = { kind: "mcp", overview: { managed: [], discovered: [] } } as const satisfies AssetSnapshot;
    expect(selectAssetRows(empty)).toEqual([]);
    const applied = { ...empty, harnesses, gatewayTerms: ["系统内置网关"] };
    expect(selectAssetRows(applied, { query: "内置网关" })).toMatchObject([
      { kind: "gateway", id: "flock", data: null, sources: ["gui", "configured"] },
    ]);
    expect(selectAssetRows(applied, { status: "running" })).toEqual([]);
  });
});
