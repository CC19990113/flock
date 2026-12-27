import type {
  ProjectionApplyResult, ProjectionStorageItem, ProjectionStorageSummary,
} from "../../../../src/types";

export const nowMs = 1_800_000_000_000;
export const origin: ProjectionStorageItem = {
  projection_id: "origin-a", role: "origin", origin_node_id: "node-a",
  local_path: "/fixture/work", path_exists: true, status: "diff_pending",
  file_count: 1, size_bytes: 128, updated_at: nowMs - 1000,
  candidate_revision: "rev-2", has_conflicts: false, last_backup_dir: "/fixture/backup",
};
export const summary: ProjectionStorageSummary = {
  root_path: "/fixture", blob_cache_path: "/fixture/cache", blob_cache_bytes: 100,
  total_sandbox_bytes: 0, total_bytes: 100, quota_total_bytes: 4096, items: [origin],
};
export const diff: ProjectionApplyResult = {
  projection_id: "origin-a", revision: "rev-2", applied: false,
  written_files: 0, deleted_files: 0, conflicts: [],
  diffs: [{ path: "main.ts", change: "modified", eol_only: false }],
};
export const readFailure = new Error("storage unavailable");
const empty = { ...summary, items: [] };

// In order: first read fails, retry succeeds, refresh fails, a later read confirms empty.
export const reads = [
  { status: "loading", data: null, error: null, expected: "loading", stale: false },
  { status: "error", data: null, error: readFailure, expected: "error", stale: false },
  { status: "ready", data: summary, error: null, expected: "ready", stale: false },
  { status: "error", data: summary, error: readFailure, expected: "error", stale: true },
  { status: "ready", data: empty, error: null, expected: "empty", stale: false },
  { status: "empty", data: empty, error: null, expected: "empty", stale: false },
  { status: "error", data: empty, error: readFailure, expected: "error", stale: true },
] as const;

export const rowCases = [
  { name: "present", change: { expires_at: nowMs + 1 },
    missingPath: false, expired: false, canAccessOrigin: true },
  { name: "absent path", change: { path_exists: false, last_error: "directory gone" },
    missingPath: true, expired: false, canAccessOrigin: false },
  { name: "exact expiry", change: { expires_at: nowMs },
    missingPath: false, expired: true, canAccessOrigin: false },
  { name: "past expiry", change: { expires_at: nowMs - 1 },
    missingPath: false, expired: true, canAccessOrigin: false },
  { name: "server expiry", change: { status: "expired", expires_at: null },
    missingPath: false, expired: true, canAccessOrigin: false },
] as const;

export const writeLocks = [
  { name: "offline", lock: { online: false } },
  { name: "busy", lock: { busy: true } },
] as const;

export const conflictCases = [
  { name: "storage flag", item: { ...origin, has_conflicts: true }, result: diff },
  { name: "projection status", item: { ...origin, status: "conflict" }, result: diff },
  { name: "diff", item: origin,
    result: { ...diff, conflicts: [{ path: "main.ts", reason: "local edits" }] } },
] satisfies { name: string; item: ProjectionStorageItem; result: ProjectionApplyResult }[];

export const config = {
  node_id: "node-a", display_name: "Demo", external_url: "https://example.invalid",
  workspace_projection_enabled: true, projection_auto_apply: true,
  projection_max_bytes: 209715201, projection_max_total_bytes: 2147483648,
  projection_sandbox_ttl_secs: 86400,
};
export const draft = {
  scopeId: 7, nodeId: "node-a",
  changes: { projection_auto_apply: false, projection_sandbox_ttl_secs: 7200 },
};
export const refreshed = {
  ...config, display_name: "Renamed", projection_max_bytes: 314572801,
  projection_sandbox_ttl_secs: 43200,
};
export const expectedPatch = { projection_auto_apply: false, projection_sandbox_ttl_secs: 7200 };
