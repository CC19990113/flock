import { describe, expect, it } from "vitest";
import {
  selectProjectionState, type ProjectionSnapshot,
} from "../../../../src/features/federation/storage/model";
import {
  config, conflictCases, diff, draft, expectedPatch, nowMs, origin, reads, refreshed,
  readFailure, rowCases, summary, writeLocks,
} from "./cases";

const ready = { status: "ready", refreshing: false, error: null } as const;
const snapshot = {
  scopeId: 7, online: true, nowMs,
  storage: { ...ready, data: summary },
  preview: { ...ready, scopeId: 7, projectionId: "origin-a", data: diff },
  config: { ...ready, data: config },
  draft,
} satisfies ProjectionSnapshot;

describe("projection storage", () => {
  it("only reports empty after a successful read, keeping stale rows and diagnostics", () => {
    for (const { status, data, error, expected, stale } of reads) {
      const state = selectProjectionState({
        ...snapshot, storage: { status, data, error, refreshing: false },
      });
      expect(state.status).toBe(expected);
      expect(state.error).toBe(error);
      expect(state.stale).toBe(stale);
      expect(state.summary).toEqual(data);
      expect(state.rows.map(row => row.item)).toEqual(data?.items ?? []);
      expect(state.canGc).toBe(expected === "ready" || expected === "empty");
      if (stale && data?.items.length) {
        expect(state.rows[0]).toMatchObject({ canApply: false, canDelete: false, canRollback: false });
      }
    }
  });

  it("rejects broken or ambiguous rows without presenting an empty result or permitting writes", () => {
    for (const items of [null, [null], [origin, { ...origin }]]) {
      const data = { ...summary, items } as typeof summary;
      const state = selectProjectionState({ ...snapshot, storage: { ...ready, data } });
      expect(state.status).toBe("error");
      expect(state.error).toBeInstanceOf(Error);
      expect(state.canGc).toBe(false);
      expect(state.rows).toHaveLength(0);
    }
  });

  it.each(rowCases)("keeps $name diagnostics and permits online cleanup", entry => {
    const item = { ...origin, ...entry.change };
    const { rows: [row] } = selectProjectionState({
      ...snapshot, storage: { ...ready, data: { ...summary, items: [item] } },
    });
    expect(row.item).toEqual(item);
    expect(row.missingPath).toBe(entry.missingPath);
    expect(row.expired).toBe(entry.expired);
    expect(row.canDelete).toBe(true);
    expect(row.canApply).toBe(entry.canAccessOrigin);
    expect(row.canRollback).toBe(entry.canAccessOrigin);
    expect(row.canDiff).toBe(entry.canAccessOrigin);
  });

  it.each(conflictCases)("blocks apply on a conflict from $name but allows inspection", ({ item, result }) => {
    const state = selectProjectionState({
      ...snapshot, storage: { ...ready, data: { ...summary, items: [item] } },
      preview: { ...snapshot.preview, data: result },
    });
    expect(state.rows[0]).toMatchObject({ conflicted: true, canApply: false, canDiff: true });
  });

  it("allows only origin actions backed by the matching record", () => {
    const items = [
      origin,
      { ...origin, projection_id: "origin-b", last_backup_dir: null },
      { ...origin, projection_id: "worker", role: "worker" as const },
    ];
    const { rows } = selectProjectionState({
      ...snapshot, storage: { ...ready, data: { ...summary, items } },
    });
    expect(rows[0]).toMatchObject({ canApply: true, canRollback: true, canDiff: true });
    expect(rows[1]).toMatchObject({ canApply: false, canRollback: false, canDiff: true });
    expect(rows[2]).toMatchObject({ canApply: false, canRollback: false, canDiff: false, canDelete: true });
  });

  it("does not apply a missing, obsolete, failed, pending or consumed preview", () => {
    const { preview } = snapshot;
    for (const candidate of [
      null, { ...preview, scopeId: 6 }, { ...preview, projectionId: "origin-b" },
      { ...preview, data: { ...diff, projection_id: "origin-b" } },
      { ...preview, data: { ...diff, revision: "rev-1" } },
      { ...preview, status: "error" as const, error: readFailure },
      { ...preview, refreshing: true }, { ...preview, data: { ...diff, applied: true } },
      { ...preview, data: { ...diff, diffs: [] } },
    ]) {
      expect(selectProjectionState({ ...snapshot, preview: candidate }).rows[0].canApply).toBe(false);
    }
  });

  it.each(writeLocks)("disables all writes while $name without losing a draft", ({ lock }) => {
    const state = selectProjectionState({ ...snapshot, ...lock });
    expect(state.canGc).toBe(false);
    expect(state.rows[0]).toMatchObject({
      canApply: false, canDelete: false, canRollback: false, canDiff: false,
    });
    expect(state.policy).toMatchObject({ dirty: true, values: expectedPatch, savePatch: null });
  });

  it("waits for storage readback before re-enabling actions", () => {
    const state = selectProjectionState({
      ...snapshot, storage: { ...snapshot.storage, refreshing: true },
    });
    expect(state).toMatchObject({ refreshing: true, canGc: false });
    expect(state.rows[0]).toMatchObject({ canApply: false, canDelete: false, canRollback: false });
  });
});

describe("independent workspace policy", () => {
  it("keeps edits on refresh, accepts updated clean fields and saves only changed projection fields", () => {
    const edits = { ...draft.changes, display_name: "other form", external_url: null };
    for (const data of [config, refreshed]) {
      const { policy } = selectProjectionState({
        ...snapshot, config: { ...ready, data }, draft: { ...draft, changes: edits },
      });
      expect(policy?.values).toEqual({
        workspace_projection_enabled: true, projection_max_bytes: data.projection_max_bytes,
        projection_max_total_bytes: 2147483648, ...expectedPatch,
      });
      expect(policy?.savePatch).toEqual(expectedPatch);
      expect(data.projection_auto_apply).toBe(true);
    }
  });

  it("ignores other identities and scopes, and drops acknowledged changes from the patch", () => {
    for (const other of [null, { ...draft, scopeId: 6 }, { ...draft, nodeId: "node-b" }]) {
      expect(selectProjectionState({ ...snapshot, draft: other }).policy).toMatchObject({
        dirty: false, savePatch: null, values: { projection_auto_apply: true },
      });
    }
    const data = { ...config, projection_auto_apply: false };
    expect(selectProjectionState({ ...snapshot, config: { ...ready, data } }).policy?.savePatch)
      .toEqual({ projection_sandbox_ttl_secs: 7200 });
  });

  it("retains an unsaved edit on configuration failure and keeps storage independent", () => {
    const result = selectProjectionState({
      ...snapshot, config: { ...snapshot.config, status: "error", error: readFailure },
    });
    expect(result.policy).toMatchObject({ dirty: true, values: expectedPatch, savePatch: null });
    expect(result.rows[0].canApply).toBe(true);
  });

  it("keeps invalid input editable without creating a save request", () => {
    for (const projection_max_bytes of [0, -1, NaN, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
      const changes = { ...draft.changes, projection_max_bytes };
      const state = selectProjectionState({ ...snapshot, draft: { ...draft, changes } });
      expect(state.policy).toMatchObject({
        values: changes, dirty: true, valid: false, savePatch: null,
      });
    }
  });
});
