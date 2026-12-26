import type { Resource, Unsubscribe } from "../contracts/desktop";
import { getScopeId, subscribeScope } from "./scope";

interface Entry<T> {
  snapshot: Resource<T>;
  listeners: Set<() => void>;
  pending?: Promise<void>;
  revision: number;
}

/**
 * One store per read endpoint, one stable snapshot/flight per resource key.
 * Own it for the lifetime of the domain, dispose on teardown. A newer pushed
 * snapshot supersedes an older read even when the read finishes last.
 */
export function createResourceStore<T>(
  read: (key: string) => Promise<T>,
  isEmpty: (data: T) => boolean = (data) => Array.isArray(data) && !data.length
) {
  const entries = new Map<string, Entry<T>>();
  const scopeId = getScopeId();
  let disposed = false;
  let detach: Unsubscribe | undefined;

  function dispose() {
    disposed = true;
    detach?.();
    for (const entry of entries.values()) entry.listeners.clear();
    entries.clear();
  }

  function update(entry: Entry<T>, patch: Partial<Resource<T>>) {
    entry.snapshot = { ...entry.snapshot, ...patch };
    for (const listener of entry.listeners) listener();
  }

  function ready(data: T): Partial<Resource<T>> {
    return { data, status: isEmpty(data) ? "empty" : "ready", refreshing: false, error: null };
  }

  function get(key: string): Entry<T> {
    const existing = entries.get(key);
    if (existing) return existing;
    if (disposed || scopeId !== getScopeId()) throw new Error("Resource store is disposed");
    detach ??= subscribeScope(dispose);
    const entry: Entry<T> = {
      revision: 0,
      listeners: new Set(),
      snapshot: {
        status: "loading", refreshing: false, data: null, error: null,
        retry: () => refresh(key),
      },
    };
    entries.set(key, entry);
    return entry;
  }

  function refresh(key: string): Promise<void> {
    if (disposed || scopeId !== getScopeId()) return Promise.resolve();
    const entry = get(key);
    if (entry.pending) return entry.pending;
    const revision = ++entry.revision;
    const current = () => !disposed && scopeId === getScopeId() && entry.revision === revision;
    const pending = Promise.resolve().then(async () => {
      if (!current()) return;
      try {
        const data = await read(key);
        if (current()) update(entry, ready(data));
      } catch (cause) {
        if (current()) update(entry, {
          status: "error", refreshing: false,
          error: cause instanceof Error ? cause : new Error(String(cause)),
        });
      }
    }).finally(() => {
      if (entry.pending === pending) entry.pending = undefined;
    });
    entry.pending = pending;
    update(entry, entry.snapshot.data === null
      ? { status: "loading", error: null }
      : { refreshing: true });
    return pending;
  }

  return {
    getSnapshot: (key: string) => get(key).snapshot,
    subscribe(key: string, listener: () => void): Unsubscribe {
      const { listeners } = get(key);
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    refresh,
    replace(key: string, data: T) {
      if (disposed) return;
      const entry = get(key);
      entry.revision++;
      update(entry, ready(data));
    },
    dispose,
  };
}
