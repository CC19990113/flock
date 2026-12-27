import type { Resource } from "../../../../contracts/desktop";
import type {
  FederationConfigView, ProjectionApplyResult, ProjectionStorageItem,
  ProjectionStorageSummary, UpdateFederationConfigRequest,
} from "../../../../types";

type ReadSnapshot<T> = Omit<Resource<T>, "retry">;

// Keep the DTO's byte/second precision even when the editor displays MiB/hours.
const defaults = {
  workspace_projection_enabled: false,
  projection_auto_apply: true,
  projection_max_bytes: 200 * 1024 * 1024,
  projection_max_total_bytes: 2048 * 1024 * 1024,
  projection_sandbox_ttl_secs: 86400,
};
type Policy = Required<Pick<UpdateFederationConfigRequest, keyof typeof defaults>>;
type Config = Pick<FederationConfigView, "node_id" | keyof Policy>;

export interface ProjectionDraft {
  readonly scopeId: number;
  readonly nodeId: string;
  /** Only locally edited fields. Remove an edit to follow the current server value. */
  readonly changes: Readonly<Partial<Policy>>;
}

export interface ProjectionSnapshot {
  readonly scopeId: number;
  readonly online: boolean;
  readonly nowMs: number;
  readonly busy?: boolean;
  readonly storage: ReadSnapshot<ProjectionStorageSummary>;
  readonly preview?: (ReadSnapshot<ProjectionApplyResult> & {
    readonly scopeId: number;
    readonly projectionId: string;
  }) | null;
  readonly config?: ReadSnapshot<Config> | null;
  readonly draft?: ProjectionDraft | null;
}

function isReady(read: ReadSnapshot<unknown>) {
  return read.status === "ready" && !read.refreshing && !read.error;
}

export function selectPolicy({ config, draft, scopeId, online, busy }:
  Pick<ProjectionSnapshot, "config" | "draft" | "scopeId" | "online" | "busy">) {
  const saved = config?.data;
  if (!config || !saved?.node_id) return null;
  const changes = draft?.scopeId === scopeId && draft.nodeId === saved.node_id
    ? draft.changes : undefined;
  const values: Policy = { ...defaults };
  const patch: Partial<Policy> = {};

  // Never spread a FederationConfigView or another form's edits into a PUT.
  const baselineValues: Partial<Policy> = saved;
  const merge = <K extends keyof Policy>(key: K) => {
    const baseline = baselineValues[key] ?? defaults[key];
    const value = changes?.[key] ?? baseline;
    values[key] = value;
    if (value !== baseline) patch[key] = value;
  };
  (Object.keys(defaults) as (keyof Policy)[]).forEach(merge);
  const dirty = Object.keys(patch).length > 0;
  const valid = Object.values(patch).every(value =>
    typeof value === "boolean" || (Number.isSafeInteger(value) && value > 0));
  const savePatch = online && !busy && isReady(config) && dirty && valid ? patch : null;
  return { values, dirty, valid, savePatch };
}

// Actions target an id, so an ambiguous list cannot safely authorize writes.
export function validSummary(data: ProjectionStorageSummary | null): data is ProjectionStorageSummary {
  if (!data || !Array.isArray(data.items)) return false;
  const seen = new Set<string>();
  for (const item of data.items) {
    if (typeof item?.projection_id !== "string" || !item.projection_id.trim() ||
        seen.has(item.projection_id) || (item.role !== "origin" && item.role !== "worker") ||
        typeof item.path_exists !== "boolean" || typeof item.has_conflicts !== "boolean" ||
        (item.expires_at != null && !Number.isFinite(item.expires_at))) return false;
    seen.add(item.projection_id);
  }
  return true;
}

function selectRow(item: ProjectionStorageItem, input: ProjectionSnapshot, canAct: boolean) {
  const { nowMs, preview, scopeId } = input;
  const missingPath = !item.path_exists;
  const expired = item.status === "expired" || (item.expires_at != null && item.expires_at <= nowMs);
  const canAccessOrigin = canAct && item.role === "origin" && !missingPath && !expired;
  const result = preview?.scopeId === scopeId && preview.projectionId === item.projection_id &&
    preview.data?.projection_id === item.projection_id ? preview.data : null;
  const conflicted = item.status === "conflict" || item.has_conflicts ||
    (result?.conflicts?.length ?? 0) > 0;

  // Fetching a diff can pull a new candidate. Require its revision in the
  // subsequent storage snapshot before allowing the id-only apply request.
  const reviewable = item.status === "diff_pending" || item.status === "ready";
  const canApply = canAccessOrigin && reviewable && !conflicted &&
    !!preview && isReady(preview) && !!result && result.applied === false &&
    !!result.revision && result.revision === item.candidate_revision &&
    Array.isArray(result.conflicts) && Array.isArray(result.diffs) && result.diffs.length > 0;
  return {
    item, missingPath, expired, conflicted,
    canDiff: canAccessOrigin, canApply,
    canRollback: canAccessOrigin && !!item.last_backup_dir,
    canDelete: canAct,
  };
}

/** Select from the current runtime scope. A failed read can still carry the last good summary. */
export function selectProjectionState(input: ProjectionSnapshot) {
  const { storage, online, busy } = input;
  const { data, refreshing } = storage;
  const summary = validSummary(data) ? data : null;
  const malformed = !summary && (data !== null || storage.status === "ready" || storage.status === "empty");
  const error = storage.error ?? (malformed ? new TypeError("Invalid workspace storage response") : null);
  const status: Resource<ProjectionStorageSummary>["status"] =
    error || storage.status === "error" ? "error" :
    storage.status === "loading" ? "loading" :
    summary?.items.length ? "ready" : "empty";
  const stale = !!summary && (!online || status === "error" || status === "loading");
  const canAct = online && !busy && !refreshing && (status === "ready" || status === "empty");
  return {
    status, error, refreshing, stale, summary,
    rows: summary?.items.map(item => selectRow(item, input, canAct)) ?? [],
    canGc: canAct,
    policy: selectPolicy(input),
  };
}
