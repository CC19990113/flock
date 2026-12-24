import React, { useCallback, useEffect, useState } from "react";
import { Copy, GitCompare, HardDrive, RefreshCw, RotateCcw, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, formatBytes } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  ProjectionApplyResult,
  ProjectionStorageItem,
  ProjectionStorageSummary,
} from "../types";
import { ConfirmDialog } from "./ui/AlertDialog";

interface WorkspaceStorageCardProps {
  online: boolean;
  compact?: boolean;
}

async function copyPathText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // ignore
  }
  return false;
}

export const WorkspaceStorageCard: React.FC<WorkspaceStorageCardProps> = ({
  online,
  compact = false,
}) => {
  const { t } = usePreferences();
  const [summary, setSummary] = useState<ProjectionStorageSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [gcBusy, setGcBusy] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<ProjectionStorageItem | null>(null);
  const [confirmGcOpen, setConfirmGcOpen] = useState(false);
  const [confirmRollbackId, setConfirmRollbackId] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [diffModal, setDiffModal] = useState<{
    item: ProjectionStorageItem;
    result: ProjectionApplyResult;
  } | null>(null);
  const [actionBusyId, setActionBusyId] = useState<string | null>(null);

  const loadStorage = useCallback(async () => {
    if (!online) return;
    setLoading(true);
    try {
      const data = await api.getWorkspaceStorage();
      setSummary(data);
    } catch (err) {
      console.error("load workspace storage failed:", err);
    } finally {
      setLoading(false);
    }
  }, [online]);

  useEffect(() => {
    void loadStorage();
  }, [loadStorage]);

  const handleGc = async () => {
    setGcBusy(true);
    try {
      const res = await api.gcWorkspaceStorage();
      toast.success(
        fmt(t.federation.workspaceGcDoneToast, {
          sandboxes: res.deleted_sandboxes.length,
          blobs: res.removed_blobs,
          size: formatBytes(res.reclaimed_bytes),
        })
      );
      await loadStorage();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setGcBusy(false);
    }
  };

  const handleDeleteConfirm = async () => {
    if (!confirmDelete) return;
    setDeleting(true);
    try {
      const res = await api.deleteWorkspaceProjection(confirmDelete.projection_id);
      toast.success(
        fmt(t.federation.workspaceDeletedToast, {
          id: confirmDelete.projection_id,
          size: formatBytes(res.reclaimed_bytes),
        })
      );
      setConfirmDelete(null);
      await loadStorage();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setDeleting(false);
    }
  };

  const handleOpenDiff = async (item: ProjectionStorageItem) => {
    setActionBusyId(item.projection_id);
    try {
      const result = await api.getWorkspaceProjectionDiff(item.projection_id, item.role === "origin");
      setDiffModal({ item, result });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setActionBusyId(null);
    }
  };

  const handleApply = async (projectionId: string) => {
    setActionBusyId(projectionId);
    try {
      const res = await api.applyWorkspaceProjection(projectionId);
      if (res.applied) {
        toast.success(
          fmt(t.federation.workspaceAppliedToast, {
            written: res.written_files,
            deleted: res.deleted_files,
          })
        );
        setDiffModal(null);
      } else {
        toast.error(
          fmt(t.federation.workspaceConflictsBanner, {
            count: res.conflicts.length,
          })
        );
        setDiffModal((prev) => (prev ? { ...prev, result: res } : prev));
      }
      await loadStorage();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setActionBusyId(null);
    }
  };

  const handleRollback = async (projectionId: string) => {
    setActionBusyId(projectionId);
    try {
      const res = await api.rollbackWorkspaceProjection(projectionId);
      toast.success(
        fmt(t.federation.workspaceRollbackToast, {
          count: res.restored_files,
        })
      );
      await loadStorage();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setActionBusyId(null);
    }
  };

  const pct =
    summary && summary.quota_total_bytes > 0
      ? Math.min(100, Math.round((summary.total_bytes / summary.quota_total_bytes) * 100))
      : 0;

  return (
    <div
      className="card"
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 12,
        padding: compact ? 12 : undefined,
      }}
    >
      <div
        style={{
          display: "flex",
          alignItems: "flex-start",
          justifyContent: "space-between",
          gap: 12,
          flexWrap: "wrap",
        }}
      >
        <div>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              gap: 6,
              fontWeight: 650,
              fontSize: "var(--text-md)",
            }}
          >
            <HardDrive size={15} />
            {t.federation.workspaceStorageTitle}
          </div>
          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
            {t.federation.workspaceStorageDesc}
          </div>
        </div>
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || loading}
            onClick={() => void loadStorage()}
          >
            <RefreshCw size={12} className={loading ? "spin" : ""} />
            {t.federation.refreshBtn}
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || gcBusy}
            onClick={() => setConfirmGcOpen(true)}
          >
            <Trash2 size={12} />
            {t.federation.workspaceGcBtn}
          </button>
        </div>
      </div>

      {summary && (
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            gap: 8,
            padding: "10px 12px",
            borderRadius: 8,
            border: "1px solid var(--border-subtle)",
            background: "var(--bg-canvas)",
            fontSize: "var(--text-xs)",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
            <span style={{ color: "var(--text-secondary)" }}>
              {t.federation.workspaceTotalUsageLabel}:{" "}
              <strong className="mono">
                {formatBytes(summary.total_bytes)} / {formatBytes(summary.quota_total_bytes)}
              </strong>{" "}
              ({pct}%)
            </span>
          </div>
          <div
            style={{
              height: 6,
              borderRadius: 999,
              background: "var(--border-subtle)",
              overflow: "hidden",
            }}
          >
            <div
              style={{
                width: `${pct}%`,
                height: "100%",
                background: pct > 85 ? "var(--red)" : "var(--accent)",
                transition: "width 200ms ease",
              }}
            />
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
            <span style={{ color: "var(--text-muted)", minWidth: 92 }}>
              {t.federation.workspaceSandboxRootLabel}:
            </span>
            <span className="mono" style={{ wordBreak: "break-all", flex: 1 }}>
              {summary.root_path}
            </span>
            <button
              type="button"
              className="btn btn-xs"
              onClick={async () => {
                if (await copyPathText(summary.root_path)) toast.success(t.federation.copiedToast);
              }}
            >
              <Copy size={11} />
            </button>
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
            <span style={{ color: "var(--text-muted)", minWidth: 92 }}>
              {t.federation.workspaceBlobCacheLabel}:
            </span>
            <span className="mono" style={{ wordBreak: "break-all", flex: 1 }}>
              {summary.blob_cache_path} ({formatBytes(summary.blob_cache_bytes)})
            </span>
            <button
              type="button"
              className="btn btn-xs"
              onClick={async () => {
                if (await copyPathText(summary.blob_cache_path)) {
                  toast.success(t.federation.copiedToast);
                }
              }}
            >
              <Copy size={11} />
            </button>
          </div>
        </div>
      )}

      {!summary || summary.items.length === 0 ? (
        <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
          {t.federation.workspaceNoProjectionsHint}
        </div>
      ) : (
        <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
          {summary.items.map((item) => (
            <div
              key={item.projection_id}
              style={{
                display: "flex",
                flexDirection: "column",
                gap: 6,
                padding: "10px 12px",
                borderRadius: 8,
                border: "1px solid var(--border-subtle)",
                background: "var(--bg-surface)",
              }}
            >
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                  flexWrap: "wrap",
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                  <span className="mono" style={{ fontWeight: 650, fontSize: "var(--text-sm)" }}>
                    {item.projection_id}
                  </span>
                  <span className="pill slate">{item.role}</span>
                  <span
                    className={`pill ${
                      item.status === "conflict" || item.status === "failed"
                        ? "red"
                        : item.status === "ready" || item.status === "applied"
                          ? "green"
                          : "amber"
                    }`}
                  >
                    {item.status}
                  </span>
                  <span className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                    {formatBytes(item.size_bytes)} · {item.file_count} {t.federation.workspaceFilesUnit}
                  </span>
                </div>
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  {item.role === "origin" && (
                    <button
                      type="button"
                      className="btn btn-xs"
                      disabled={actionBusyId === item.projection_id}
                      onClick={() => void handleOpenDiff(item)}
                    >
                      <GitCompare size={11} />
                      {t.federation.workspaceDiffBtn}
                    </button>
                  )}
                  {item.last_backup_dir && (
                    <button
                      type="button"
                      className="btn btn-xs"
                      disabled={actionBusyId === item.projection_id}
                      onClick={() => setConfirmRollbackId(item.projection_id)}
                    >
                      <RotateCcw size={11} />
                      {t.federation.workspaceRollbackBtn}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-xs btn-danger"
                    disabled={deleting}
                    onClick={() => setConfirmDelete(item)}
                  >
                    <Trash2 size={11} />
                    {t.federation.workspaceDeleteBtn}
                  </button>
                </div>
              </div>
              {item.local_path && (
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    gap: 6,
                    fontSize: "var(--text-xs)",
                    color: "var(--text-muted)",
                  }}
                >
                  <span className="mono" style={{ wordBreak: "break-all", flex: 1 }}>
                    {item.local_path}
                  </span>
                  <button
                    type="button"
                    className="btn btn-xs"
                    onClick={async () => {
                      if (await copyPathText(item.local_path || "")) {
                        toast.success(t.federation.copiedToast);
                      }
                    }}
                  >
                    <Copy size={10} />
                  </button>
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {diffModal && (
        <div className="modal-backdrop" onClick={() => setDiffModal(null)}>
          <div
            className="modal"
            style={{ maxWidth: 760, maxHeight: "80vh", display: "flex", flexDirection: "column" }}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-header">
              <strong>
                {t.federation.workspaceDiffTitle} — {diffModal.item.projection_id}
              </strong>
              <button type="button" className="btn btn-xs" onClick={() => setDiffModal(null)}>
                ✕
              </button>
            </div>
            <div className="modal-body" style={{ overflowY: "auto", display: "flex", flexDirection: "column", gap: 10 }}>
              {diffModal.result.conflicts.length > 0 && (
                <div
                  style={{
                    padding: "8px 10px",
                    borderRadius: 6,
                    border: "1px solid var(--red)",
                    background: "var(--red-soft)",
                    fontSize: "var(--text-xs)",
                  }}
                >
                  <strong>
                    {fmt(t.federation.workspaceConflictsBanner, {
                      count: diffModal.result.conflicts.length,
                    })}
                  </strong>
                  <ul style={{ margin: "6px 0 0 18px" }}>
                    {diffModal.result.conflicts.map((c) => (
                      <li key={c.path} className="mono">
                        {c.path} — {c.reason}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              {diffModal.result.diffs.map((d) => (
                <div
                  key={d.path}
                  style={{
                    border: "1px solid var(--border-subtle)",
                    borderRadius: 6,
                    overflow: "hidden",
                  }}
                >
                  <div
                    style={{
                      padding: "4px 8px",
                      fontSize: "var(--text-xs)",
                      background: "var(--bg-canvas)",
                      fontWeight: 600,
                    }}
                    className="mono"
                  >
                    [{d.change}] {d.path} {d.eol_only ? "(EOL only)" : ""}
                  </div>
                  {d.unified_diff && (
                    <pre
                      className="mono"
                      style={{
                        margin: 0,
                        padding: 8,
                        fontSize: 11,
                        overflowX: "auto",
                        whiteSpace: "pre-wrap",
                      }}
                    >
                      {d.unified_diff}
                    </pre>
                  )}
                </div>
              ))}
            </div>
            <div className="modal-footer">
              <button type="button" className="btn" onClick={() => setDiffModal(null)}>
                {t.federation.cancelBtn}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                disabled={
                  diffModal.result.conflicts.length > 0 ||
                  actionBusyId === diffModal.item.projection_id
                }
                onClick={() => void handleApply(diffModal.item.projection_id)}
              >
                {t.federation.workspaceApplyBtn}
              </button>
            </div>
          </div>
        </div>
      )}

      <ConfirmDialog
        open={confirmDelete !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmDelete(null);
        }}
        title={t.federation.workspaceDeleteConfirmTitle}
        description={
          confirmDelete?.role === "origin"
            ? fmt(t.federation.workspaceDeleteOriginConfirmDesc, {
                id: confirmDelete.projection_id,
                path: confirmDelete.local_path || "",
              })
            : fmt(t.federation.workspaceDeleteConfirmDesc, {
                path: confirmDelete?.local_path || confirmDelete?.projection_id || "",
                size: formatBytes(confirmDelete?.size_bytes ?? 0),
              })
        }
        confirmLabel={t.federation.workspaceDeleteBtn}
        cancelLabel={t.federation.cancelBtn}
        destructive
        busy={deleting}
        onConfirm={() => void handleDeleteConfirm()}
      />

      <ConfirmDialog
        open={confirmGcOpen}
        onOpenChange={setConfirmGcOpen}
        title={t.federation.workspaceGcConfirmTitle}
        description={t.federation.workspaceGcConfirmDesc}
        confirmLabel={t.federation.workspaceGcBtn}
        cancelLabel={t.federation.cancelBtn}
        destructive
        busy={gcBusy}
        onConfirm={async () => {
          setConfirmGcOpen(false);
          await handleGc();
        }}
      />

      <ConfirmDialog
        open={confirmRollbackId !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmRollbackId(null);
        }}
        title={t.federation.workspaceRollbackConfirmTitle}
        description={fmt(t.federation.workspaceRollbackConfirmDesc, {
          id: confirmRollbackId || "",
        })}
        confirmLabel={t.federation.workspaceRollbackBtn}
        cancelLabel={t.federation.cancelBtn}
        destructive
        busy={confirmRollbackId !== null && actionBusyId === confirmRollbackId}
        onConfirm={async () => {
          const pid = confirmRollbackId;
          setConfirmRollbackId(null);
          if (pid) await handleRollback(pid);
        }}
      />
    </div>
  );
};
