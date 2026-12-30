import type { ModuleActionResponse, ModuleId, ModuleStatusSnapshot } from "../../types";

export type ModuleAction = "install" | "update" | "uninstall" | "enable" | "disable";
type Response = ModuleActionResponse | ModuleStatusSnapshot;
type ReadResult =
  | { status: "ready"; modules: ModuleStatusSnapshot[] }
  | { status: "legacy" }
  | { status: "error"; message: string }
  | { status: "retired" };
type ActionResult =
  | { status: "accepted" | "complete" | "timeout" }
  | { status: "error"; message: string }
  | { status: "unconfirmed" };

type Options = {
  inScope: () => boolean;
  list: (controller: AbortController) => Promise<ModuleStatusSnapshot[]>;
  legacy: (error: unknown) => boolean;
  onRead: (result: Exclude<ReadResult, { status: "retired" }>) => void;
  onLoading: (loading: boolean) => void;
  onBusy: (id: ModuleId, action: ModuleAction | undefined) => void;
};

function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

function complete(kind: ModuleAction, response: Response, row: ModuleStatusSnapshot) {
  if (row.installing) return false;
  if (kind === "uninstall") return !row.installed && !row.enabled && !row.running;
  if (!row.installed) return false;
  if ((kind === "update" || kind === "install") && response.version &&
      row.version?.replace(/^v/, "") !== response.version.replace(/^v/, "")) return false;
  if (kind === "disable") return !row.enabled && !row.running;
  if (kind === "update" && !response.enabled) return !row.enabled && !row.running;
  return row.enabled && row.running;
}

// One instance per connection scope. All readers share one list request. A
// post-action check must start *after* the POST, never reuse a pre-POST list.
export function createModuleRequests(options: Options) {
  let sequence = 0;
  const actions = new Map<ModuleId, { sequence: number; controller: AbortController }>();
  let pending: { controller: AbortController; promise: Promise<ReadResult> } | undefined;

  function refresh(): Promise<ReadResult> {
    if (!options.inScope()) return Promise.resolve({ status: "retired" });
    if (pending) return pending.promise;
    const controller = new AbortController();
    const current = () => options.inScope() && pending?.controller === controller;
    options.onLoading(true);
    const promise = (async (): Promise<ReadResult> => {
      // Defer invocation so even a synchronous transport error has an owner.
      await Promise.resolve();
      if (!current()) return { status: "retired" };
      try {
        const modules = await options.list(controller);
        if (!current()) return { status: "retired" };
        if (!Array.isArray(modules) || modules.some(row => !row?.id || !row.descriptor ||
            typeof row.installed !== "boolean" || typeof row.enabled !== "boolean" ||
            typeof row.running !== "boolean" || typeof row.installing !== "boolean")) {
          throw new Error("Invalid module list");
        }
        const result = { status: "ready" as const, modules };
        options.onRead(result);
        return result;
      } catch (error) {
        if (!current()) return { status: "retired" };
        const result = options.legacy(error)
          ? { status: "legacy" as const }
          : { status: "error" as const, message: message(error) };
        options.onRead(result);
        return result;
      } finally {
        if (current()) {
          pending = undefined;
          options.onLoading(false);
        }
      }
    })();
    pending = { controller, promise };
    return promise;
  }

  async function run(
    id: ModuleId,
    kind: ModuleAction,
    post: (controller: AbortController) => Promise<Response>,
    notify: (result: ActionResult) => void,
  ) {
    if (!options.inScope() || actions.has(id)) return;
    const request = { sequence: ++sequence, controller: new AbortController() };
    actions.set(id, request);
    const current = () => options.inScope() && actions.get(id)?.sequence === request.sequence;
    options.onBusy(id, kind);
    try {
      const response = await post(request.controller);
      if (!current()) return;
      if (response?.id !== id) throw new Error("Unexpected module response");
      if ("last_error" in response && response.last_error &&
          (kind !== "disable" || response.enabled || response.running)) {
        throw new Error(response.last_error);
      }
      if (response.installing) notify({ status: "accepted" });
      if (pending) {
        await pending.promise;
        if (!current()) return;
      }

      const deadline = Date.now() + 60_000;
      let ready = false;
      while (current() && Date.now() < deadline) {
        const result = await refresh();
        if (!current()) return;
        if (result.status !== "ready") {
          notify({ status: "unconfirmed" });
          return;
        }
        const row = result.modules.find(item => item.id === id);
        if (!row) {
          notify({ status: "unconfirmed" });
          return;
        }
        // Disabling a failed module may retain the old startup error.
        const priorFailure = kind === "disable" && !row.enabled && !row.running &&
          "last_error" in response && response.last_error === row.last_error;
        if (row.last_error && !priorFailure) {
          notify({ status: "error", message: row.last_error });
          return;
        }
        // The Hub clears installing before restarting an updated sidecar.
        // The old process may still be running in the first snapshot.
        if (complete(kind, response, row)) {
          if (kind !== "update" || ready) {
            notify({ status: "complete" });
            return;
          }
          ready = true;
        } else {
          ready = false;
        }
        await new Promise(resolve => setTimeout(resolve, 1000));
      }
      if (current()) notify({ status: "timeout" });
    } catch (error) {
      if (current()) {
        notify({ status: "error", message: message(error) });
        void refresh();
      }
    } finally {
      if (current()) {
        actions.delete(id);
        options.onBusy(id, undefined);
      }
    }
  }

  function reset() {
    pending?.controller.abort();
    pending = undefined;
    for (const request of actions.values()) request.controller.abort();
    actions.clear();
  }

  return { refresh, run, reset };
}
