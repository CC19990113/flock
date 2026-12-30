import { useSyncExternalStore } from "react";
import type { ModuleId, ModuleStatusSnapshot } from "../../types";

export type ModuleState =
  | { status: "unloaded" | "error" | "legacy" }
  | { status: "ready"; modules: ModuleStatusSnapshot[] };

let state: ModuleState = { status: "unloaded" };
const busy = new Set<ModuleId>();
const listeners = new Set<() => void>();

export function getModuleState(): ModuleState {
  return state;
}

export function getModulesSnapshot(): ModuleStatusSnapshot[] | null {
  return state.status === "ready" ? state.modules : null;
}

export function setModulesSnapshot(
  modules: ModuleStatusSnapshot[] | null,
  unavailable: "unloaded" | "error" | "legacy" = "unloaded",
): void {
  if (!modules && unavailable === "unloaded") busy.clear();
  state = modules ? { status: "ready", modules } : { status: unavailable };
  for (const listener of listeners) listener();
}

export function setModuleBusy(id: ModuleId, pending: boolean) {
  if (pending) busy.add(id);
  else busy.delete(id);
  for (const listener of listeners) listener();
}

export function subscribeModules(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useModulesSnapshot(): ModuleStatusSnapshot[] | null {
  return useSyncExternalStore(subscribeModules, getModulesSnapshot, getModulesSnapshot);
}

export function isModuleAvailable(
  modules: readonly ModuleStatusSnapshot[] | null | undefined,
  id: ModuleId,
): boolean {
  const entry = modules?.find(item => item.id === id);
  return !!entry?.installed && entry.enabled && !entry.installing && (id === "iroh" || entry.running);
}

function active(snapshot: ModuleState, id: ModuleId): boolean {
  // Only a confirmed unsupported list endpoint (404/405) gets legacy behavior.
  return !busy.has(id) && (snapshot.status === "legacy" ||
    (snapshot.status === "ready" && isModuleAvailable(snapshot.modules, id)));
}

export function useModuleActive(id: ModuleId): boolean {
  const snapshot = () => active(state, id);
  return useSyncExternalStore(subscribeModules, snapshot, snapshot);
}

// Re-read the store at submit time: a new snapshot can precede React's render.
export function canSubmitWorktree(selected: boolean, available = active(state, "worktree")): boolean {
  return !selected || available;
}
