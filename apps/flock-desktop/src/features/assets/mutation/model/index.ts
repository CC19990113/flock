import type {
  AdoptMcpRequest,
  AdoptSkillRequest,
  ApplyResult,
  AssetMutationResult,
  HarnessTarget,
  RollbackMcpRequest,
  RollbackSkillRequest,
} from "../../../../types";

type Harness = Exclude<HarnessTarget, "all">;
type Result = ApplyResult | AssetMutationResult;
type HarnessOperation = (target: Harness, dry_run: boolean) => Promise<ApplyResult>;
type AssetOperation<T> = (body: T) => Promise<AssetMutationResult>;

interface Confirmation<T> {
  readonly action: "confirm";
  readonly operation: string;
  readonly target: string;
  readonly impact: string;
  readonly params: T;
}

// The caller supplies DTOs without the wire flag. Only this guard selects the phase.
export type MutationRequest<T extends object = object> =
  | { action: "applyHarness" | "rollbackHarness"; target: Harness }
  | { action: "adoptMcp"; params: Omit<AdoptMcpRequest, "dry_run"> }
  | { action: "adoptSkill"; params: Omit<AdoptSkillRequest, "dry_run"> }
  | { action: "rollbackMcp"; params: Omit<RollbackMcpRequest, "dry_run"> }
  | { action: "rollbackSkill"; params: Omit<RollbackSkillRequest, "dry_run"> }
  | Confirmation<T>;

export interface MutationOperations<T extends object = object> {
  applyHarness?: HarnessOperation;
  rollbackHarness?: HarnessOperation;
  adoptMcp?: AssetOperation<AdoptMcpRequest>;
  adoptSkill?: AssetOperation<AdoptSkillRequest>;
  rollbackMcp?: AssetOperation<RollbackMcpRequest>;
  rollbackSkill?: AssetOperation<RollbackSkillRequest>;
  /** Use the supplied frozen payload rather than reading live form state. */
  confirm?: (request: Confirmation<T>) => void | Promise<void>;
  /** Bind to the originating desktop scope and connection, if applicable. */
  isCurrent?: () => boolean;
}

interface MutationItem<T extends object> {
  readonly request: MutationRequest<T>;
  readonly status: "pending" | "ready" | "unchanged" | "succeeded" | "failed";
  readonly preview?: Result;
  readonly result?: Result;
  readonly error?: string;
}

export interface MutationSnapshot<T extends object = object> {
  readonly status: "idle" | "previewing" | "ready" | "unchanged" | "writing"
    | "succeeded" | "partial" | "failed";
  readonly items: readonly MutationItem<T>[];
}

// Request and result DTOs are plain records, arrays and primitives. Keep caller
// drafts mutable and preserve optional properties, nulls and ordered lists.
function freeze<T>(value: T): T {
  if (value && typeof value === "object" && !Object.isFrozen(value)) {
    Object.freeze(value);
    for (const child of Object.values(value)) freeze(child);
  }
  return value;
}

function sameDto(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a) && Array.isArray(b) && a.length !== b.length) return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) =>
    Object.hasOwn(b, key) && sameDto(Reflect.get(a, key), Reflect.get(b, key))
  );
}

function hasChanges(request: MutationRequest, result: Result) {
  if (request.action === "applyHarness" || request.action === "rollbackHarness") {
    if (!("target" in result) || result.target !== request.target ||
      typeof result.changed !== "boolean" || typeof result.needs_restart !== "boolean" ||
      typeof result.diff_preview !== "string") {
      throw new Error("Invalid Harness response");
    }
    return result.changed;
  }
  if (!("actions" in result) || !Array.isArray(result.actions) ||
    !result.actions.every((item) => item && typeof item.action === "string" &&
      typeof item.harness === "string" && typeof item.path === "string" &&
      typeof item.summary === "string" && typeof item.diff_preview === "string")) {
    throw new Error("Invalid asset action list");
  }
  return result.actions.length > 0;
}

/**
 * Keep one guard per editor/scope. Call invalidate on each edit (including
 * changing back), and pass the exact rendered review plus current DTOs to
 * confirm. A stale or busy action returns null. A batch is an explicit list
 * of targets because the aggregate Harness endpoint loses individual errors.
 */
export function createMutationGuard<T extends object = object>(operations: MutationOperations<T>) {
  const ops = { ...operations };
  const listeners = new Set<() => void>();
  const idle = freeze<MutationSnapshot<T>>({ status: "idle", items: [] });
  let snapshot = idle;
  let disposed = false;

  function publish(next: MutationSnapshot<T>) {
    snapshot = freeze(next);
    for (const listener of listeners) listener();
    return next;
  }

  function invalidate() {
    if (disposed || snapshot.status === "writing") return false;
    if (snapshot !== idle) publish(idle);
    return true;
  }

  function current(token: MutationSnapshot<T>) {
    return !disposed && snapshot === token;
  }

  async function run(item: MutationItem<T>, dry_run: boolean): Promise<MutationItem<T>> {
    const req = item.request;
    try {
      if (ops.isCurrent && !ops.isCurrent()) throw new Error("Inactive mutation scope");
      if (req.action === "confirm") {
        if (!req.target.trim() || !req.operation.trim() || !req.impact.trim() || !ops.confirm) {
          throw new Error("Missing confirmation details or operation");
        }
        if (dry_run) return { request: req, status: "ready" };
        await ops.confirm(req);
        return { request: req, status: "succeeded" };
      }

      let result: Result | undefined;
      switch (req.action) {
        case "applyHarness":
        case "rollbackHarness":
          result = await ops[req.action]?.(req.target, dry_run);
          break;
        case "adoptMcp":
          result = await ops.adoptMcp?.(freeze({ ...req.params, dry_run }));
          break;
        case "adoptSkill":
          result = await ops.adoptSkill?.(freeze({ ...req.params, dry_run }));
          break;
        case "rollbackMcp":
          result = await ops.rollbackMcp?.(freeze({ ...req.params, dry_run }));
          break;
        case "rollbackSkill":
          result = await ops.rollbackSkill?.(freeze({ ...req.params, dry_run }));
          break;
      }
      if (!result || result.dry_run !== dry_run || typeof result.message !== "string") {
        throw new Error("Missing operation or invalid mutation response");
      }
      const changed = hasChanges(req, result);
      const data = structuredClone(result);
      if (!dry_run) return { ...item, status: "succeeded", result: data };
      return { request: req, status: changed ? "ready" : "unchanged", preview: data };
    } catch (error) {
      return { ...item, status: "failed", error: error instanceof Error ? error.message : String(error) };
    }
  }

  async function prepare(requests: readonly MutationRequest<T>[]) {
    if (disposed || snapshot.status === "writing") return null;
    invalidate();
    if (!requests.length) return null;

    const items: MutationItem<T>[] = structuredClone(requests).map((request) => ({
      request, status: "pending",
    }));
    const token = publish({ status: "previewing", items });
    const reviewed: MutationItem<T>[] = [];
    const targets = new Set<string>(["all"]);
    for (const item of items) {
      if (!current(token)) return null;
      const req = item.request;
      if (req.action === "applyHarness" || req.action === "rollbackHarness") {
        if (!req.target || targets.has(req.target)) {
          reviewed.push({ ...item, status: "failed", error: "Expected distinct Harness targets" });
          continue;
        }
        targets.add(req.target);
      }
      reviewed.push(await run(item, true));
    }
    if (!current(token)) return null;
    if (ops.isCurrent && !ops.isCurrent()) {
      invalidate();
      return null;
    }
    // A preview failure blocks the whole review. Never silently change its scope.
    const status = reviewed.some((item) => item.status === "failed") ? "failed"
      : reviewed.some((item) => item.status === "ready") ? "ready" : "unchanged";
    return publish({ status, items: reviewed });
  }

  function matches(review: MutationSnapshot<T>, requests: readonly MutationRequest<T>[]) {
    return current(review) && sameDto(review.items.map((item) => item.request), requests);
  }

  async function confirm(review: MutationSnapshot<T>, requests: readonly MutationRequest<T>[]) {
    if (!current(review) || review.status !== "ready") return null;
    if (!matches(review, requests)) {
      invalidate();
      return null;
    }
    // Consume the exact review synchronously, before the first injected call.
    const token = publish({ status: "writing", items: review.items });
    const results: MutationItem<T>[] = [];
    for (const item of review.items) {
      if (!current(token)) return null;
      results.push(item.status === "ready" ? await run(item, false) : item);
    }
    if (!current(token)) return null;
    const failed = results.some((item) => item.status === "failed");
    const succeeded = results.some((item) => item.status === "succeeded");
    return publish({ status: failed ? (succeeded ? "partial" : "failed") : "succeeded", items: results });
  }

  return {
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      if (!disposed) listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    prepare,
    matches,
    confirm,
    invalidate,
    cancel: invalidate,
    dispose() {
      disposed = true;
      listeners.clear();
      snapshot = idle;
    },
  };
}
