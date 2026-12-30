import { useSyncExternalStore } from "react";
import type { ModuleId, ModuleStatusSnapshot } from "../../types";

let currentModules: ModuleStatusSnapshot[] | null = null;
const listeners = new Set<() => void>();

function emit() {
  for (const listener of listeners) listener();
}

export function getModulesSnapshot(): ModuleStatusSnapshot[] | null {
  return currentModules;
}

export function setModulesSnapshot(modules: ModuleStatusSnapshot[] | null): void {
  currentModules = modules;
  emit();
}

export function subscribeModules(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useModulesSnapshot(): ModuleStatusSnapshot[] | null {
  return useSyncExternalStore(
    subscribeModules,
    getModulesSnapshot,
    getModulesSnapshot
  );
}

/**
 * Returns `true` when the module is installed & enabled, or when the module list
 * has not been loaded from the hub yet (preserving graceful fallback for older
 * hubs and standalone unit tests). Returns `false` strictly when the hub reported
 * this module as not installed or disabled.
 */
export function isModuleAvailable(
  modules: readonly ModuleStatusSnapshot[] | null | undefined,
  id: ModuleId
): boolean {
  if (!modules) return true;
  const entry = modules.find((item) => item.id === id);
  if (!entry) return true;
  return entry.installed && entry.enabled;
}

export function useModuleActive(id: ModuleId): boolean {
  const modules = useModulesSnapshot();
  return isModuleAvailable(modules, id);
}
