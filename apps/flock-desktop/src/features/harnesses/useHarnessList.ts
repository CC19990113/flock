import { useLayoutEffect, useRef, useState } from "react";
import { api } from "../../api";
import { createResourceStore, type LegacyPageProps, type Resource } from "../../runtime";
import type { HarnessDetection } from "../../types";

export function validList(list: HarnessDetection[]) {
  const seen = new Set<string>();
  return Array.isArray(list) && list.every(h => {
    if (!h || typeof h.id !== "string" || !h.id.trim() || seen.has(h.id)) return false;
    seen.add(h.id);
    return typeof h.name === "string" && typeof h.details === "string" &&
      [h.installed, h.applied, h.running, h.phase2].every(flag => typeof flag === "boolean") &&
      [h.running_cli, h.running_gui, h.supports_cli, h.supports_gui]
        .every(flag => flag === undefined || typeof flag === "boolean");
  });
}

type List = HarnessDetection[];
const key = "harnesses";

/** Shell snapshots supersede outstanding page reads, including an empty list.
 * Only manual refreshes, initial discovery and reconnect need a page read. */
export function useHarnessList(
  { online, harnesses, onHarnessesUpdated }: LegacyPageProps["harnesses"], invalid: string,
) {
  const store = useRef<ReturnType<typeof createResourceStore<List>> | null>(null);
  const latest = useRef({ invalid, onHarnessesUpdated });
  const [resource, setResource] = useState<Resource<List>>(() => {
    const malformed = harnesses && !validList(harnesses);
    // The shell starts with [] before discovery. A later [] is authoritative.
    const data = !malformed && harnesses?.length ? harnesses : null;
    return {
      data, status: malformed ? "error" : data ? "ready" : "loading",
      error: malformed ? new Error(invalid) : null, refreshing: false, retry: refresh,
    };
  });
  const lastGood = useRef(resource.data);
  const supplied = useRef(harnesses);

  async function refresh() {
    const current = store.current;
    if (current) await current.refresh(key);
  }

  useLayoutEffect(() => {
    latest.current = { invalid, onHarnessesUpdated };
  }, [invalid, onHarnessesUpdated]);

  useLayoutEffect(() => {
    if (harnesses === supplied.current) return;
    supplied.current = harnesses;
    if (!harnesses) return;
    if (!validList(harnesses)) {
      setResource(prev => ({ ...prev, status: "error", error: new Error(latest.current.invalid) }));
      return;
    }
    lastGood.current = harnesses;
    if (store.current) store.current.replace(key, harnesses);
    else setResource(prev => ({
      ...prev, data: harnesses, status: harnesses.length ? "ready" : "empty", error: null,
    }));
  }, [harnesses]);

  const reconnect = useRef(!online);
  useLayoutEffect(() => {
    if (!online) {
      reconnect.current = true;
      setResource(prev => ({ ...prev, refreshing: false }));
      return;
    }
    let fromPage: List | undefined;
    const current = createResourceStore(async () => {
      const list = await api.listHarnesses();
      if (!validList(list)) throw new Error(latest.current.invalid);
      fromPage = list;
      return list;
    });
    store.current = current;
    if (lastGood.current) current.replace(key, lastGood.current);
    current.subscribe(key, () => {
      const snapshot = current.getSnapshot(key);
      setResource({ ...snapshot, retry: refresh });
      if (snapshot.data && !snapshot.refreshing && !snapshot.error) {
        lastGood.current = snapshot.data;
        if (snapshot.data === fromPage) {
          fromPage = undefined;
          latest.current.onHarnessesUpdated?.(snapshot.data);
        }
      }
    });
    if (reconnect.current || !lastGood.current?.length) void refresh();
    reconnect.current = false;
    return () => {
      store.current = null;
      current.dispose();
    };
  }, [online]);

  return resource;
}
