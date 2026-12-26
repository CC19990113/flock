import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { WorkspaceStorageCard } from "../../../../src/components/WorkspaceStorageCard";
import { assertMessageParity } from "../../../../src/runtime";
import { selectProjectionState } from "../../../../src/features/federation/storage/model";
import { WorkspaceStorage } from "../../../../src/features/federation/storage/view";
import { StorageList, Usage } from "../../../../src/features/federation/storage/view/StorageList";
import { FileChanges } from "../../../../src/features/federation/storage/view/ProjectionDiff";
import { storageMessages } from "../../../../src/features/federation/storage/view/messages";
import { checkDiff, checkStorage, matchesTarget } from "../../../../src/features/federation/storage/view/useStorage";
import { federation } from "../../shared/data";
import { diff, nowMs, origin, summary } from "./cases";

// The desktop view-state hook is client-only. Static renders need no effects or transports.
vi.mock("../../../../src/runtime", async importOriginal => ({
  ...await importOriginal<typeof import("../../../../src/runtime")>(),
  useDesktop: () => ({ scopeId: 7, online: true }),
  useViewState: (_tab: string, _key: unknown, initial: unknown) => [initial, vi.fn()],
}));

function render(content: ReactNode, language = "en") {
  vi.stubGlobal("navigator", { language });
  return renderToStaticMarkup(<PreferencesProvider>{content}</PreferencesProvider>);
}

describe("workspace entry points", () => {
  it("uses bilingual labels with identical parameters", () => {
    assertMessageParity(storageMessages["zh-CN"], storageMessages.en);
    const screen = render(<WorkspaceStorage online={false} status={federation} onRefresh={vi.fn()} />, "zh-CN");
    expect(screen).toContain("投影策略");
    expect(screen).toContain("已离线");
    expect(screen).not.toContain("暂无任何工作区投影");
  });

  it("mounts the policy only on the new route and never reports a pending read as empty", () => {
    const legacy = render(<WorkspaceStorageCard online compact />);
    const next = render(<WorkspaceStorage online status={federation} onRefresh={vi.fn()} />);
    for (const screen of [legacy, next]) {
      expect(screen).toContain("Workspace Sandboxes &amp; Storage");
      expect(screen).toContain("Loading");
      expect(screen).not.toContain("No workspace projections");
    }
    expect(legacy).not.toContain("Projection policy");
    expect(next).toContain("Projection policy");
    expect(next).toContain('value="200"');
    expect(next).toContain('value="2048"');
    expect(next).toContain('value="24"');
  });

  it("prioritizes problems, exposes expiry and failure diagnostics, and locks offline actions", () => {
    const missing = {
      ...origin, projection_id: "missing-b", path_exists: false, last_error: "disk unavailable",
      expires_at: nowMs, has_conflicts: true,
    };
    const { rows } = selectProjectionState({
      scopeId: 7, online: false, nowMs, storage: {
        status: "ready", error: null, refreshing: false, data: { ...summary, items: [origin, missing] },
      },
    });
    const markup = render(<StorageList rows={rows} onConfirm={vi.fn()} onDiff={vi.fn()} />);
    expect(markup.indexOf("missing-b")).toBeLessThan(markup.indexOf("origin-a"));
    expect(markup).toContain("Path missing");
    expect(markup).toContain("Expired ");
    expect(markup).toContain("disk unavailable");
    expect(markup).toContain("Conflicts block applying changes");
    const actions = markup.match(/<button[^>]*>/g) ?? [];
    expect(actions).toHaveLength(8);
    expect(actions.filter(button => !button.includes("disabled"))).toHaveLength(2);
    expect(actions.filter(button => !button.includes("disabled")).every(button => button.includes("Copy"))).toBe(true);
  });

  it("keeps usage and both copy targets available for a confirmed empty list", () => {
    const usage = render(<Usage summary={{ ...summary, items: [], quota_total_bytes: 50 }} />);
    expect(usage).toContain("200%");
    expect(usage).toContain("Over quota");
    expect(usage).toContain('aria-label="Copy /fixture"');
    expect(usage).toContain('aria-label="Copy /fixture/cache"');
  });

  it("groups changes by file and leaves large patches unmounted until expansion", () => {
    const markup = render(<FileChanges result={{
      ...diff, conflicts: [{ path: "README.md", reason: "local file edited" }],
      diffs: [{ ...diff.diffs[0], unified_diff: "+large content", eol_only: true },
        { path: "old.txt", change: "deleted", eol_only: false }],
    }} />);
    expect(markup).toContain("local file edited");
    expect(markup).toContain("main.ts");
    expect(markup).toContain("old.txt");
    expect(markup).toContain("Line endings only");
    expect(markup.match(/<details/g)).toHaveLength(2);
    expect(markup).not.toContain("large content");
  });
});

it("rejects bad reads before they can replace cached storage or authorize a different revision", () => {
  expect(checkStorage(summary, "invalid")).toBe(summary);
  expect(checkDiff(diff, origin.projection_id, "invalid")).toBe(diff);
  expect(() => checkStorage({ ...summary, items: [origin, origin] }, "invalid")).toThrow("invalid");
  expect(() => checkStorage({ ...summary, total_bytes: NaN }, "invalid")).toThrow("invalid");
  expect(() => checkDiff(diff, "not-origin-a", "invalid")).toThrow("invalid");
  expect(() => checkDiff({ ...diff, revision: "" }, origin.projection_id, "invalid")).toThrow("invalid");
  expect(() => checkDiff({ ...diff, diffs: [null!] }, origin.projection_id, "invalid")).toThrow("invalid");
});

it("revalidates the revision, backup, directory and identity on confirmation", () => {
  const ready = { status: "ready", refreshing: false, error: null } as const;
  const readback = (item = origin) => ({
    scopeId: 7, online: true, nowMs,
    storage: { ...ready, data: { ...summary, items: [item] } },
    preview: { ...ready, scopeId: 7, projectionId: origin.projection_id, data: diff },
  });
  for (const action of ["apply", "rollback", "delete"] as const) {
    expect(matchesTarget(action, origin, readback())).toBe(true);
    expect(matchesTarget(action, origin, readback({ ...origin, local_path: "/other" }))).toBe(false);
    expect(matchesTarget(action, origin, readback({ ...origin, origin_node_id: "other" }))).toBe(false);
  }
  expect(matchesTarget("apply", origin, readback({ ...origin, candidate_revision: "rev-3" }))).toBe(false);
  expect(matchesTarget("apply", origin, readback({ ...origin, has_conflicts: true }))).toBe(false);
  expect(matchesTarget("rollback", origin, readback({ ...origin, last_backup_dir: "/new" }))).toBe(false);
  expect(matchesTarget("delete", origin, readback({ ...origin, updated_at: nowMs }))).toBe(false);
});
