import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api } from "../../../../api";
import { createResourceStore, useViewState, type Resource } from "../../../../runtime";
import type { ProjectionApplyResult, ProjectionStorageItem, ProjectionStorageSummary } from "../../../../types";
import { selectProjectionState, validSummary, type ProjectionSnapshot } from "../model";

const initial: Resource<ProjectionStorageSummary> = {
  status: "loading", error: null, data: null, refreshing: false, retry: async () => {},
};

export function checkStorage(data: ProjectionStorageSummary, message: string) {
  if (!validSummary(data) || typeof data.root_path !== "string" || typeof data.blob_cache_path !== "string" ||
      ![data.total_bytes, data.total_sandbox_bytes, data.blob_cache_bytes, data.quota_total_bytes].every(Number.isFinite) ||
      data.items.some(item => typeof item.status !== "string" ||
        !Number.isFinite(item.file_count) || !Number.isFinite(item.size_bytes) ||
        (item.local_path != null && typeof item.local_path !== "string") ||
        (item.last_backup_dir != null && typeof item.last_backup_dir !== "string") ||
        (item.candidate_revision != null && typeof item.candidate_revision !== "string") ||
        (item.last_error != null && typeof item.last_error !== "string"))) {
    throw new Error(message);
  }
  return data;
}

export function checkDiff(result: ProjectionApplyResult, id: string, message: string) {
  if (!result || result.projection_id !== id || !result.revision || typeof result.revision !== "string" ||
      typeof result.applied !== "boolean" || !Number.isFinite(result.written_files) ||
      !Number.isFinite(result.deleted_files) || !Array.isArray(result.conflicts) || !Array.isArray(result.diffs) ||
      result.conflicts.some(c => typeof c?.path !== "string" || typeof c.reason !== "string") ||
      result.diffs.some(d => typeof d?.path !== "string" || typeof d.change !== "string" ||
        (d.unified_diff != null && typeof d.unified_diff !== "string"))) {
    throw new Error(message);
  }
  return result;
}

// The mutation endpoints accept only an id. Recheck the exact target after the user
// has spent time reviewing a preview or confirmation, before sending the write.
export function matchesTarget(
  action: "apply" | "rollback" | "delete", item: ProjectionStorageItem, input: ProjectionSnapshot,
) {
  const row = selectProjectionState(input).rows.find(r => r.item.projection_id === item.projection_id);
  if (!row || row.item.role !== item.role || row.item.origin_node_id !== item.origin_node_id ||
      row.item.local_path !== item.local_path || row.item.base_revision !== item.base_revision) return false;
  if (action === "apply") return row.canApply;
  if (action === "rollback") return row.canRollback && row.item.last_backup_dir === item.last_backup_dir;
  return row.canDelete && row.item.updated_at === item.updated_at;
}

// The panel is keyed by desktop scope. Only the in-flight lock survives a tab change.
// Reconnect and write completion both require a fresh read before any further action.
export function useStorage(online: boolean, badData: string) {
  const [busy, setBusy] = useViewState("federation", "workspace-writing", false);
  const [storage, setStorage] = useState(initial);
  const last = useRef<ProjectionStorageSummary | null>(null);
  const locked = useRef(false);
  const generation = useRef(0);

  useLayoutEffect(() => {
    generation.current++;
    return () => { generation.current++; };
  }, [online]);

  useLayoutEffect(() => {
    if (!online || busy) return;
    const store = createResourceStore(
      async () => checkStorage(await api.getWorkspaceStorage(), badData),
      data => data.items.length === 0,
    );
    const key = "storage";
    if (last.current) store.replace(key, last.current);
    store.subscribe(key, () => {
      const next = store.getSnapshot(key);
      last.current = next.data;
      setStorage(next);
    });
    void store.refresh(key);
    return store.dispose;
  }, [online, busy, badData]);

  async function write(action: (current: () => boolean) => Promise<void>) {
    if (!online || busy || locked.current) return;
    const token = generation.current;
    locked.current = true;
    setBusy(true);
    try {
      await action(() => token === generation.current);
    } catch (error) {
      if (token === generation.current) throw error;
    } finally {
      locked.current = false;
      setBusy(false);
    }
  }
  return { storage, busy, write };
}

// Re-evaluate exactly at the next expiry, without a background polling loop.
export function useExpiryClock(summary: ProjectionStorageSummary | null) {
  const [, setTick] = useState(0);
  const now = Date.now();
  let next = Infinity;
  for (const { expires_at } of summary?.items ?? []) {
    if (expires_at != null && expires_at > now) next = Math.min(next, expires_at);
  }
  useEffect(() => {
    if (!Number.isFinite(next)) return;
    const timer = setTimeout(() => setTick(value => value + 1), Math.min(2147483647, next - Date.now()));
    return () => clearTimeout(timer);
  }, [next, now]);
  return now;
}
