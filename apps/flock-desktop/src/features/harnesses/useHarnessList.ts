import { useLayoutEffect, useRef, useState } from "react";
import { api } from "../../api";
import { createReadGate } from "./reads";
import type { LegacyPageProps, Resource } from "../../runtime";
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

/** Shell snapshots supersede outstanding page reads, including an empty list.
 * A post-write read must finish independently of any older pending requests. */
export function useHarnessList(
  { online, harnesses, onHarnessesUpdated }: LegacyPageProps["harnesses"], invalid: string,
) {
  const [gate] = useState(createReadGate);
  const connected = useRef(false);
  const verifying = useRef(false);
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

  function refresh() {
    return read(false);
  }

  function read(afterWrite: boolean) {
    if (!connected.current) return Promise.resolve();
    if (afterWrite) verifying.current = true;
    setResource(prev => prev.data === null
      ? { ...prev, status: "loading", error: null }
      : { ...prev, refreshing: true });
    return gate.read(async () => {
      const list = await api.listHarnesses();
      if (!validList(list)) throw new Error(latest.current.invalid);
      return list;
    }, list => {
      verifying.current = false;
      accept(list);
      latest.current.onHarnessesUpdated?.(list);
    }, afterWrite, reason => {
      verifying.current = false;
      setResource(prev => ({ ...prev, status: "error", refreshing: false,
        error: reason instanceof Error ? reason : new Error(String(reason)) }));
    });
  }

  function accept(list: List) {
    lastGood.current = list;
    setResource(prev => ({
      ...prev, data: list, status: list.length ? "ready" : "empty", refreshing: false, error: null,
    }));
  }

  useLayoutEffect(() => {
    latest.current = { invalid, onHarnessesUpdated };
  }, [invalid, onHarnessesUpdated]);

  useLayoutEffect(() => {
    if (harnesses === supplied.current) return;
    supplied.current = harnesses;
    // A shell read may have started before a write. Require the post-write GET.
    if (!harnesses || verifying.current || harnesses === lastGood.current) return;
    gate.invalidate();
    if (!validList(harnesses)) {
      setResource(prev => ({ ...prev, status: "error", refreshing: false, error: new Error(latest.current.invalid) }));
      return;
    }
    accept(harnesses);
  }, [harnesses, gate]);

  const reconnect = useRef(!online);
  useLayoutEffect(() => {
    connected.current = online;
    if (!online) {
      reconnect.current = true;
      setResource(prev => ({ ...prev, refreshing: false }));
      return;
    }
    if (reconnect.current || !lastGood.current?.length) void refresh();
    reconnect.current = false;
    return () => {
      connected.current = false;
      verifying.current = false;
      gate.invalidate();
    };
  }, [online, gate]);

  return { ...resource, refreshAfterWrite: () => read(true) };
}
