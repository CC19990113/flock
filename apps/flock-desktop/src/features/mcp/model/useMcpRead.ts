import { useLayoutEffect, useRef, useState } from "react";
import { createResourceStore, type Resource } from "../../../runtime";

// A mounted reader owns one resource and no persistent copy of server details.
// Retain its last value across reconnects, but never across different queries.
export function useMcpRead<T>(
  online: boolean, key: string, load: (key: string) => Promise<T>, revision = 0,
): Resource<T> {
  const [resource, setResource] = useState<Resource<T>>({
    status: "loading", data: null, refreshing: false, error: null, retry: async () => {},
  });
  const previous = useRef<{ key: string; data: T } | null>(null);
  useLayoutEffect(() => {
    if (previous.current?.key !== key) previous.current = null;
    if (!online) {
      setResource({
        status: "loading", data: previous.current?.data ?? null,
        refreshing: false, error: null, retry: async () => {},
      });
      return;
    }
    const store = createResourceStore(load, () => false);
    if (previous.current) store.replace(key, previous.current.data);
    store.subscribe(key, () => {
      const value = store.getSnapshot(key);
      if (value.data !== null) previous.current = { key, data: value.data };
      setResource(value);
    });
    void store.refresh(key);
    return store.dispose;
  }, [key, load, online, revision]);
  return resource;
}
