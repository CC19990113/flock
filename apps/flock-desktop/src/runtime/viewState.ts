import { useSyncExternalStore, type Dispatch, type SetStateAction } from "react";
import type { NavTab } from "../contracts/desktop";
import { getScopeId, subscribeScope } from "./scope";

type ViewKey = string | readonly [name: string, resourceId: string];
type ViewEntry<T> = {
  getSnapshot: () => T;
  subscribe: (listener: () => void) => () => void;
  set: Dispatch<SetStateAction<T>>;
};

const views = new Map<string, ViewEntry<unknown>>();
subscribeScope(() => views.clear());

// This cache is only for UI choices and anchors, never credentials, event
// payloads or whole server records. Reject accidental structured secret input.
const privateField = /token|password|secret|api[_-]?key|private[_-]?key|raw[_-]?event|^payload$/i;
function checkViewValue(value: unknown, depth = 0): void {
  if (value == null || ["string", "boolean", "number"].includes(typeof value)) return;
  if (depth > 8 || typeof value !== "object" ||
      (!Array.isArray(value) && Object.getPrototypeOf(value) !== Object.prototype)) {
    throw new TypeError("View state requires lightweight UI values");
  }
  for (const [key, part] of Object.entries(value)) {
    if (privateField.test(key)) throw new TypeError("Private data cannot be stored in view state");
    checkViewValue(part, depth + 1);
  }
}

/** Use [name, resourceId] for per-room, per-goal and other resource-local state. */
export function useViewState<T>(
  tab: NavTab,
  key: ViewKey,
  initial: T | (() => T)
): [T, Dispatch<SetStateAction<T>>] {
  const scopeId = useSyncExternalStore(subscribeScope, getScopeId, getScopeId);
  const name = typeof key === "string" ? key : key[0];
  if (privateField.test(name)) throw new TypeError("Private view state key");
  const id = JSON.stringify([scopeId, tab, key]);
  let view = views.get(id) as ViewEntry<T> | undefined;
  if (!view) {
    let value = typeof initial === "function" ? (initial as () => T)() : initial;
    checkViewValue(value);
    const listeners = new Set<() => void>();
    view = {
      getSnapshot: () => value,
      subscribe(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      set(action) {
        if (scopeId !== getScopeId()) return;
        const next = typeof action === "function" ? (action as (prev: T) => T)(value) : action;
        if (Object.is(value, next)) return;
        checkViewValue(next);
        value = next;
        for (const listener of listeners) listener();
      },
    };
    views.set(id, view as ViewEntry<unknown>);
  }
  return [useSyncExternalStore(view.subscribe, view.getSnapshot, view.getSnapshot), view.set];
}
