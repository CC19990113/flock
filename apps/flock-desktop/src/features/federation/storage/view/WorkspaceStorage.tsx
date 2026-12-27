import { useLayoutEffect, useRef, useState } from "react";
import { HardDrive, RefreshCw, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, formatBytes } from "../../../../api";
import { AsyncState, Badge, Button, ConfirmDialog, Toolbar } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop } from "../../../../runtime";
import type { FederationStatusResponse, ProjectionStorageItem } from "../../../../types";
import { selectProjectionState, type ProjectionSnapshot } from "../model";
import { storageMessages } from "./messages";
import { PolicyEditor } from "./PolicyEditor";
import { ProjectionDiff } from "./ProjectionDiff";
import { StorageList, Usage } from "./StorageList";
import { checkDiff, checkStorage, matchesTarget, useExpiryClock, useStorage } from "./useStorage";
import styles from "./storage.module.css";

export interface WorkspaceStorageProps {
  online: boolean;
  status: FederationStatusResponse | null;
  onRefresh: () => Promise<void>;
}

export function WorkspaceStorage(props: WorkspaceStorageProps) {
  return <ProjectionStoragePanel online={props.online} policy={props} />;
}

interface PanelProps {
  online: boolean;
  compact?: boolean;
  policy?: WorkspaceStorageProps;
}

// The legacy card already has a separate policy form. Both entry points use
// the same readback, confirmation and write guards for storage operations.
export function ProjectionStoragePanel(props: PanelProps) {
  const desktop = useDesktop();
  return <Panel {...props} online={props.online && desktop.online}
    key={desktop.scopeId} scopeId={desktop.scopeId} />;
}

type Confirmation = { kind: "gc" } | { kind: "delete" | "rollback"; item: ProjectionStorageItem };

function Panel({ online, scopeId, compact, policy }: PanelProps & { scopeId: number }) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const { storage, busy, write } = useStorage(online, m.badData);
  const [confirm, setConfirm] = useState<Confirmation | null>(null);
  const [preview, setPreview] = useState<ProjectionSnapshot["preview"]>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const request = useRef(0);
  const nowMs = useExpiryClock(storage.data);
  const input = { storage, scopeId, online, nowMs, busy, preview };
  const state = selectProjectionState(input);
  const selected = state.rows.find(row => row.item.projection_id === preview?.projectionId);

  useLayoutEffect(() => {
    if (!online && !busy) {
      setConfirm(null);
      setPreview(null);
    }
    return () => { request.current++; };
  }, [online, busy]);

  function closeDiff() {
    request.current++;
    setPreview(null);
  }

  async function showDiff(id: string, button?: HTMLButtonElement) {
    if (!state.rows.some(row => row.item.projection_id === id && row.canDiff)) return;
    if (button) trigger.current = button;
    const index = ++request.current;
    const base = { scopeId, projectionId: id, refreshing: false };
    setPreview({ ...base, status: "loading", data: null, error: null });
    try {
      const data = checkDiff(await api.getWorkspaceProjectionDiff(id, true), id, m.badData);
      if (index !== request.current) return;
      // The Hub pulled a candidate. Don't unlock apply with the pre-pull summary.
      await storage.retry();
      if (index === request.current) setPreview({ ...base, status: "ready", data, error: null });
    } catch (reason) {
      if (index !== request.current) return;
      const error = reason instanceof Error ? reason : new Error(String(reason));
      setPreview({ ...base, status: "error", data: null, error });
    }
  }

  async function recheck(action: "apply" | "rollback" | "delete", item: ProjectionStorageItem) {
    const data = checkStorage(await api.getWorkspaceStorage(), m.badData);
    if (!matchesTarget(action, item, {
      ...input, nowMs: Date.now(), storage: { data, status: "ready", refreshing: false, error: null },
    })) throw new Error(action === "apply" ? m.changed : m.unavailable);
  }

  async function apply() {
    if (!preview?.data || !selected?.canApply) return;
    const id = preview.projectionId;
    try {
      await write(async current => {
        await recheck("apply", selected.item);
        if (!current()) return;
        const result = checkDiff(await api.applyWorkspaceProjection(id), id, m.badData);
        if (!current()) return;
        if (result.revision !== preview.data?.revision) throw new Error(m.changed);
        if (!result.applied || result.conflicts.length) {
          if (!result.conflicts.length) throw new Error(m.unavailable);
          setPreview({ ...preview, data: result });
          return;
        }
        closeDiff();
        toast.success(fmt(t.workspaceAppliedToast, {
          written: result.written_files, deleted: result.deleted_files,
        }));
      });
    } catch (reason) {
      // A failed write may have reached the Hub. Require a new preview.
      setPreview({ ...preview, status: "error", data: null,
        error: reason instanceof Error ? reason : new Error(String(reason)) });
    }
  }

  function confirmation(target: Confirmation) {
    if (target.kind === "gc") return {
      title: t.workspaceGcConfirmTitle, label: t.workspaceGcBtn,
      description: t.workspaceGcConfirmDesc,
    };
    const { item } = target;
    const id = item.projection_id;
    if (target.kind === "rollback") return {
      title: t.workspaceRollbackConfirmTitle, label: t.workspaceRollbackBtn,
      description: fmt(t.workspaceRollbackConfirmDesc, { id }),
    };
    return {
      title: t.workspaceDeleteConfirmTitle, label: t.workspaceDeleteBtn,
      description: item.role === "origin"
        ? fmt(t.workspaceDeleteOriginConfirmDesc, { id, path: item.local_path ?? "" })
        : fmt(t.workspaceDeleteConfirmDesc, { path: item.local_path || id, size: formatBytes(item.size_bytes) }),
    };
  }

  async function submit(target: Confirmation) {
    const fresh = selectProjectionState({ ...input, nowMs: Date.now() });
    const allowed = target.kind === "gc" ? fresh.canGc : fresh.rows.some(row =>
      row.item === target.item && (target.kind === "rollback" ? row.canRollback : row.canDelete));
    if (!allowed) throw new Error(m.unavailable);
    try {
      await write(async current => {
        let message: string;
        if (target.kind !== "gc") {
          await recheck(target.kind, target.item);
          if (!current()) return;
        }
        if (target.kind === "rollback") {
          const id = target.item.projection_id;
          const result = await api.rollbackWorkspaceProjection(id);
          if (!result?.ok || result.projection_id !== id || !Number.isFinite(result.restored_files)) {
            throw new Error(m.badData);
          }
          message = fmt(t.workspaceRollbackToast, { count: result.restored_files });
        } else {
          const result = target.kind === "gc" ? await api.gcWorkspaceStorage() :
            await api.deleteWorkspaceProjection(target.item.projection_id);
          if (!Array.isArray(result?.deleted_sandboxes) || !Number.isFinite(result.removed_blobs) ||
              !Number.isFinite(result.reclaimed_bytes)) throw new Error(m.badData);
          const size = formatBytes(result.reclaimed_bytes);
          message = target.kind === "gc" ? fmt(t.workspaceGcDoneToast, {
            sandboxes: result.deleted_sandboxes.length, blobs: result.removed_blobs, size,
          }) : fmt(t.workspaceDeletedToast, { id: target.item.projection_id, size });
        }
        if (current()) toast.success(message);
      });
    } catch (reason) {
      toast.error(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setConfirm(null);
    }
  }

  const info = confirm && confirmation(confirm);
  const list = <StorageList rows={state.rows} onDiff={showDiff}
    onConfirm={(kind, item) => setConfirm({ kind, item })} />;
  return (
    <section className={styles.panel} data-compact={compact || undefined}
      aria-label={t.workspaceStorageTitle}>
      <div className={styles.header}>
        <h3><HardDrive size={18} aria-hidden />{t.workspaceStorageTitle}</h3>
        <Toolbar aria-label={t.workspaceStorageTitle}>
          <Button disabled={!online || busy || storage.status === "loading"} busy={state.refreshing && online}
            onClick={() => void storage.retry()}>
            <RefreshCw size={15} aria-hidden />{t.refreshBtn}
          </Button>
          <Button disabled={!state.canGc} onClick={() => setConfirm({ kind: "gc" })}>
            <Trash2 size={15} aria-hidden />{t.workspaceGcBtn}
          </Button>
        </Toolbar>
      </div>
      {!online && <div role="status"><Badge tone="warning">{m.offline}</Badge></div>}
      {state.summary && <Usage summary={state.summary} />}
      {policy && (policy.status?.config?.node_id ?
        <PolicyEditor key={policy.status.config.node_id} config={policy.status.config}
          scopeId={scopeId} online={online} onRefresh={policy.onRefresh} busy={busy} write={write} /> :
        <div className={styles.line} role="status">{m.noConfig}
          <Button disabled={!online || busy} onClick={() => void policy.onRefresh()}>{m.retry}</Button>
        </div>)}
      {online ? (
        <AsyncState resource={{ ...storage, status: state.status, data: state.summary, error: state.error }}
          empty={t.workspaceNoProjectionsHint}>{() => list}</AsyncState>
      ) : state.summary && list}
      {preview && <ProjectionDiff preview={preview} row={selected} trigger={trigger}
        busy={busy} onClose={closeDiff} onApply={apply} retry={() => showDiff(preview.projectionId)} />}
      {confirm && info && (
        <ConfirmDialog open title={info.title} confirmLabel={info.label} cancelLabel={t.cancelBtn}
          description={<div className={styles.stack}>
            {confirm.kind !== "gc" && <code>{confirm.item.projection_id}</code>}
            {info.description}
          </div>}
          destructive busy={busy} onConfirm={() => submit(confirm)}
          onOpenChange={open => { if (!open) setConfirm(null); }} />
      )}
    </section>
  );
}
