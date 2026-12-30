import { useLayoutEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ChevronDown,
  Copy,
  GitCompare,
  HardDrive,
  RefreshCw,
  RotateCcw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatBytes } from "../api";
import { fmt } from "../i18n";
import { cn } from "@/lib/utils";
import { usePreferences } from "../PreferencesContext";
import { useDesktop } from "../runtime";
import type {
  ProjectionApplyResult,
  ProjectionFileDiff,
  ProjectionStorageItem,
  ProjectionStorageSummary,
} from "../types";
import { selectProjectionState, type ProjectionSnapshot } from "../features/federation/storage/model";
import { storageMessages } from "../features/federation/storage/view/messages";
import {
  checkDiff,
  checkStorage,
  matchesTarget,
  useExpiryClock,
  useStorage,
} from "../features/federation/storage/view/useStorage";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardAction,
  CardContent,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  CollapsibleContent,
  CollapsibleRoot,
  CollapsibleTrigger,
} from "@/components/ui/Collapsible";
import {
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogRoot,
  DialogTitle,
} from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";

export interface WorkspaceStorageCardProps {
  online: boolean;
  compact?: boolean;
}

type ProjectionRow = ReturnType<typeof selectProjectionState>["rows"][number];
type Confirmation = { kind: "gc" } | { kind: "delete" | "rollback"; item: ProjectionStorageItem };

function needsAttention(row: ProjectionRow) {
  return (
    row.conflicted ||
    row.missingPath ||
    row.expired ||
    Boolean(row.item.last_error) ||
    row.item.status === "failed"
  );
}

function statusBadgeVariant(row: ProjectionRow): "default" | "secondary" | "destructive" | "success" | "warning" | "outline" {
  const { status } = row.item;
  if (status === "failed" || row.conflicted) return "destructive";
  if (needsAttention(row)) return "warning";
  if (status === "ready" || status === "applied") return "success";
  return "secondary";
}

function CopyPathLine({ path, label }: { path: string; label?: string }) {
  const { t, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];

  async function handleCopy() {
    try {
      await navigator.clipboard.writeText(path);
      toast.success(t.federation.copiedToast);
    } catch {
      toast.error(m.copyFailed);
    }
  }

  return (
    <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
      {label && <span className="shrink-0">{label}</span>}
      <code className="min-w-0 flex-1 truncate rounded bg-secondary/70 px-1.5 py-0.5 font-mono text-[11px] text-foreground">
        {path}
      </code>
      <Button
        variant="ghost"
        size="icon-xs"
        aria-label={fmt(m.copy, { path })}
        onClick={() => void handleCopy()}
      >
        <Copy className="size-3.5" aria-hidden="true" />
      </Button>
    </div>
  );
}

function StorageUsageBar({ summary }: { summary: ProjectionStorageSummary }) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const { total_bytes: used, quota_total_bytes: quota } = summary;
  const percent = quota > 0 ? Math.round((100 * used) / quota) : null;
  const clampedPercent = quota > 0 ? Math.min(100, Math.max(0, (100 * used) / quota)) : 0;
  const overQuota = quota > 0 && used > quota;
  const [locationsOpen, setLocationsOpen] = useState(false);

  return (
    <div className="flex flex-col gap-2 rounded-lg bg-secondary/40 px-3.5 py-3">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2">
          <span className="font-medium text-foreground">{t.workspaceTotalUsageLabel}</span>
          {overQuota && <Badge variant="warning">{m.over}</Badge>}
        </div>
        <div className="flex items-center gap-2 font-mono text-muted-foreground tabular-nums">
          <span>
            {formatBytes(used)} / {formatBytes(quota)}
          </span>
          {percent !== null && (
            <span className={cn("font-semibold", overQuota ? "text-amber-600 dark:text-amber-300" : "text-foreground")}>
              {percent}%
            </span>
          )}
        </div>
      </div>

      {quota > 0 && (
        <div
          role="progressbar"
          aria-label={t.workspaceTotalUsageLabel}
          aria-valuenow={used}
          aria-valuemin={0}
          aria-valuemax={quota}
          className="h-1.5 w-full overflow-hidden rounded-full bg-secondary"
        >
          <div
            className={cn(
              "h-full rounded-full transition-all duration-300",
              overQuota ? "bg-amber-500" : "bg-primary"
            )}
            style={{ width: `${clampedPercent}%` }}
          />
        </div>
      )}

      <CollapsibleRoot open={locationsOpen} onOpenChange={setLocationsOpen}>
        <CollapsibleTrigger asChild>
          <button
            type="button"
            className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] font-medium text-muted-foreground transition-colors hover:text-foreground"
          >
            <ChevronDown
              className={cn("size-3.5 transition-transform", locationsOpen && "rotate-180")}
              aria-hidden="true"
            />
            {m.locations}
          </button>
        </CollapsibleTrigger>
        <CollapsibleContent className="mt-2 flex flex-col gap-1.5 border-t border-border/60 pt-2">
          <CopyPathLine path={summary.root_path} label={t.workspaceSandboxRootLabel} />
          <CopyPathLine
            path={summary.blob_cache_path}
            label={`${t.workspaceBlobCacheLabel} (${formatBytes(summary.blob_cache_bytes)})`}
          />
        </CollapsibleContent>
      </CollapsibleRoot>
    </div>
  );
}

function FileDiffItem({ file }: { file: ProjectionFileDiff }) {
  const { resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const [open, setOpen] = useState(false);
  const { change, path, eol_only, unified_diff } = file;
  const label =
    change === "added" || change === "modified" || change === "deleted"
      ? m[change]
      : change;
  const badgeVariant =
    change === "deleted" ? "destructive" : change === "added" ? "success" : "secondary";

  return (
    <CollapsibleRoot
      open={open}
      onOpenChange={setOpen}
      className="rounded-lg border border-border bg-background/50"
    >
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="flex w-full cursor-pointer items-center gap-2 px-3 py-2 text-left text-xs transition-colors hover:bg-secondary/50"
        >
          <ChevronDown
            className={cn("size-3.5 shrink-0 text-muted-foreground transition-transform", open && "rotate-180")}
            aria-hidden="true"
          />
          <Badge variant={badgeVariant}>{label}</Badge>
          <code className="min-w-0 flex-1 truncate font-mono text-foreground">{path}</code>
          {eol_only && <Badge variant="outline">{m.eol}</Badge>}
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent className="border-t border-border">
        {open &&
          (unified_diff ? (
            <pre className="max-h-72 overflow-auto p-3 font-mono text-[11px] leading-relaxed text-foreground">
              <code>{unified_diff}</code>
            </pre>
          ) : (
            <p className="px-3 py-2 text-xs text-muted-foreground">{m.noText}</p>
          ))}
      </CollapsibleContent>
    </CollapsibleRoot>
  );
}

function DiffChangesList({ result }: { result: ProjectionApplyResult }) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center gap-2 text-xs text-muted-foreground">
        <span>{m.revision}</span>
        <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] text-foreground">
          {result.revision}
        </code>
      </div>

      {result.conflicts.length > 0 && (
        <div
          role="alert"
          className="flex flex-col gap-1.5 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2.5 text-xs text-destructive"
        >
          <div className="flex items-center gap-1.5 font-medium">
            <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
            <span>{fmt(t.workspaceConflictsBanner, { count: result.conflicts.length })}</span>
          </div>
          <ul className="list-disc space-y-1 pl-5">
            {result.conflicts.map((conflict) => (
              <li key={conflict.path}>
                <code className="font-mono">{conflict.path}</code> — {conflict.reason}
              </li>
            ))}
          </ul>
        </div>
      )}

      {result.diffs.length === 0 ? (
        <p className="py-4 text-center text-xs text-muted-foreground">{m.noFiles}</p>
      ) : (
        <div className="flex flex-col gap-2">
          {result.diffs.map((file) => (
            <FileDiffItem key={file.path} file={file} />
          ))}
        </div>
      )}
    </div>
  );
}

function StoragePanelInner({
  online,
  scopeId,
  compact = false,
}: {
  online: boolean;
  scopeId: number;
  compact?: boolean;
}) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const { storage, busy, write } = useStorage(online, m.badData);
  const [confirm, setConfirm] = useState<Confirmation | null>(null);
  const [preview, setPreview] = useState<ProjectionSnapshot["preview"]>(null);
  const [query, setQuery] = useState("");
  const nowMs = useExpiryClock(storage.data);
  const input = { storage, scopeId, online, nowMs, busy, preview };
  const state = selectProjectionState(input);
  const selected = state.rows.find((row) => row.item.projection_id === preview?.projectionId);

  const sortedRows = useMemo(
    () => [...state.rows].sort((a, b) => Number(needsAttention(b)) - Number(needsAttention(a))),
    [state.rows]
  );

  const filteredRows = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return sortedRows;
    return sortedRows.filter(({ item }) => {
      const hay = [item.projection_id, item.local_path, item.role, item.status, item.last_error]
        .filter(Boolean)
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [sortedRows, query]);

  useLayoutEffect(() => {
    if (!online && !busy) {
      setConfirm(null);
      setPreview(null);
    }
  }, [online, busy]);

  useLayoutEffect(() => {
    setPreview(null);
  }, [scopeId]);

  function closeDiff() {
    setPreview(null);
  }

  async function showDiff(id: string) {
    if (!state.rows.some((row) => row.item.projection_id === id && row.canDiff)) return;
    const base = { scopeId, projectionId: id, refreshing: false };
    const loading = { ...base, status: "loading" as const, data: null, error: null };
    setPreview(loading);
    try {
      const data = checkDiff(await api.getWorkspaceProjectionDiff(id, true), id, m.badData);
      await storage.retry();
      setPreview(current => current === loading ? { ...base, status: "ready", data, error: null } : current);
    } catch (reason) {
      const error = reason instanceof Error ? reason : new Error(String(reason));
      setPreview(current => current === loading ? { ...base, status: "error", data: null, error } : current);
    }
  }

  async function recheck(action: "apply" | "rollback" | "delete", item: ProjectionStorageItem) {
    const data = checkStorage(await api.getWorkspaceStorage(), m.badData);
    if (
      !matchesTarget(action, item, {
        ...input,
        nowMs: Date.now(),
        storage: { data, status: "ready", refreshing: false, error: null },
      })
    ) {
      throw new Error(action === "apply" ? m.changed : m.unavailable);
    }
  }

  async function applyProjection() {
    if (!preview?.data || !selected?.canApply) return;
    const id = preview.projectionId;
    try {
      await write(async (current) => {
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
        toast.success(
          fmt(t.workspaceAppliedToast, {
            written: result.written_files,
            deleted: result.deleted_files,
          })
        );
      });
    } catch (reason) {
      setPreview({
        ...preview,
        status: "error",
        data: null,
        error: reason instanceof Error ? reason : new Error(String(reason)),
      });
    }
  }

  function getConfirmationMeta(target: Confirmation) {
    if (target.kind === "gc") {
      return {
        title: t.workspaceGcConfirmTitle,
        label: t.workspaceGcBtn,
        description: t.workspaceGcConfirmDesc,
      };
    }
    const { item } = target;
    const id = item.projection_id;
    if (target.kind === "rollback") {
      return {
        title: t.workspaceRollbackConfirmTitle,
        label: t.workspaceRollbackBtn,
        description: fmt(t.workspaceRollbackConfirmDesc, { id }),
      };
    }
    return {
      title: t.workspaceDeleteConfirmTitle,
      label: t.workspaceDeleteBtn,
      description:
        item.role === "origin"
          ? fmt(t.workspaceDeleteOriginConfirmDesc, { id, path: item.local_path ?? "" })
          : fmt(t.workspaceDeleteConfirmDesc, {
              path: item.local_path || id,
              size: formatBytes(item.size_bytes),
            }),
    };
  }

  async function submitConfirmation(target: Confirmation) {
    const fresh = selectProjectionState({ ...input, nowMs: Date.now() });
    const allowed =
      target.kind === "gc"
        ? fresh.canGc
        : fresh.rows.some(
            (row) =>
              row.item === target.item &&
              (target.kind === "rollback" ? row.canRollback : row.canDelete)
          );
    if (!allowed) throw new Error(m.unavailable);
    try {
      await write(async (current) => {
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
          const result =
            target.kind === "gc"
              ? await api.gcWorkspaceStorage()
              : await api.deleteWorkspaceProjection(target.item.projection_id);
          if (
            !Array.isArray(result?.deleted_sandboxes) ||
            !Number.isFinite(result.removed_blobs) ||
            !Number.isFinite(result.reclaimed_bytes)
          ) {
            throw new Error(m.badData);
          }
          const size = formatBytes(result.reclaimed_bytes);
          message =
            target.kind === "gc"
              ? fmt(t.workspaceGcDoneToast, {
                  sandboxes: result.deleted_sandboxes.length,
                  blobs: result.removed_blobs,
                  size,
                })
              : fmt(t.workspaceDeletedToast, { id: target.item.projection_id, size });
        }
        if (current()) toast.success(message);
      });
    } catch (reason) {
      toast.error(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setConfirm(null);
    }
  }

  const confirmMeta = confirm ? getConfirmationMeta(confirm) : null;
  const zh = resolvedLocale.toLowerCase().startsWith("zh");

  return (
    <Card data-compact={compact || undefined} className="overflow-hidden">
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-3 border-b border-border/70 py-3.5">
        <CardTitle className="flex items-center gap-2 text-sm">
          <HardDrive className="size-4 text-primary" aria-hidden="true" />
          <span>{t.workspaceStorageTitle}</span>
        </CardTitle>
        <CardAction>
          <Button
            variant="outline"
            size="sm"
            disabled={!online || busy || storage.status === "loading"}
            onClick={() => void storage.retry()}
          >
            <RefreshCw
              className={cn("size-3.5", state.refreshing && online && "animate-spin")}
              aria-hidden="true"
            />
            {t.refreshBtn}
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={!state.canGc}
            onClick={() => setConfirm({ kind: "gc" })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
            {t.workspaceGcBtn}
          </Button>
        </CardAction>
      </CardHeader>

      <CardContent className="flex flex-col gap-3 pt-4">
        {!online && (
          <div role="status">
            <Badge variant="warning">{m.offline}</Badge>
          </div>
        )}

        {state.summary && <StorageUsageBar summary={state.summary} />}

        {online && state.status === "loading" && (
          <div role="status" className="flex flex-col gap-2 py-2">
            <span className="text-xs text-muted-foreground">
              {zh ? "正在加载…" : "Loading…"}
            </span>
            <Skeleton className="h-12 w-full" />
            <Skeleton className="h-12 w-full" />
          </div>
        )}

        {online && state.status === "error" && (
          <div
            role="alert"
            className="flex items-center justify-between gap-3 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2.5 text-xs text-destructive"
          >
            <span>{state.error?.message || m.badData}</span>
            <Button variant="outline" size="sm" onClick={() => void storage.retry()}>
              {m.retry}
            </Button>
          </div>
        )}

        {state.status !== "loading" && state.summary && (
          <>
            {sortedRows.length > 0 && (
              <div className="relative">
                <Search
                  className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
                  aria-hidden="true"
                />
                <Input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={zh ? "搜索投影 ID、路径或状态…" : "Search projection ID, path, or status…"}
                  className="h-8 pl-8 pr-8 text-xs"
                />
                {query && (
                  <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={zh ? "清空搜索" : "Clear search"}
                    className="absolute top-1/2 right-1 -translate-y-1/2"
                    onClick={() => setQuery("")}
                  >
                    <X className="size-3" aria-hidden="true" />
                  </Button>
                )}
              </div>
            )}

            {sortedRows.length === 0 ? (
              <p className="py-6 text-center text-xs text-muted-foreground">
                {t.workspaceNoProjectionsHint}
              </p>
            ) : filteredRows.length === 0 ? (
              <p className="py-6 text-center text-xs text-muted-foreground">
                {zh ? "没有匹配的投影记录" : "No matching projections"}
              </p>
            ) : (
              <ul
                aria-label={m.projections}
                className="divide-y divide-border overflow-hidden rounded-lg border border-border/80 bg-background/40"
              >
                {filteredRows.map((row) => {
                  const { item, expired, missingPath, conflicted } = row;
                  const { projection_id: id, status, expires_at: expires } = item;
                  const statusLabel = Object.hasOwn(m.statuses, status) ? m.statuses[status] : status;
                  return (
                    <li key={id} className="flex flex-col gap-2 px-3.5 py-3">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                          <code className="truncate font-mono text-xs font-semibold text-foreground">
                            {id}
                          </code>
                          <Badge variant="outline">{m[item.role]}</Badge>
                          <Badge variant={statusBadgeVariant(row)}>{statusLabel}</Badge>
                        </div>
                        <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
                          {formatBytes(item.size_bytes)} · {item.file_count} {t.workspaceFilesUnit}
                        </span>
                      </div>

                      <div className="flex flex-wrap items-center gap-1.5">
                        <Badge variant={missingPath ? "destructive" : "secondary"}>
                          {missingPath ? m.missing : m.exists}
                        </Badge>
                        <Badge variant={expired ? "warning" : "secondary"}>
                          {expires == null
                            ? expired
                              ? m.statuses.expired
                              : m.noExpiry
                            : fmt(expired ? m.expiredAt : m.expires, {
                                time: new Date(expires).toLocaleString(resolvedLocale),
                              })}
                        </Badge>
                        {conflicted && <Badge variant="destructive">{m.conflict}</Badge>}
                      </div>

                      {item.last_error && (
                        <div className="rounded-md bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
                          {m.lastError} · {item.last_error}
                        </div>
                      )}

                      {item.local_path && <CopyPathLine path={item.local_path} />}

                      <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                        {item.role === "origin" && (
                          <Button
                            variant="outline"
                            size="sm"
                            disabled={!row.canDiff}
                            onClick={() => void showDiff(id)}
                          >
                            <GitCompare className="size-3.5" aria-hidden="true" />
                            {t.workspaceDiffBtn}
                          </Button>
                        )}
                        {item.role === "origin" && item.last_backup_dir && (
                          <Button
                            variant="outline"
                            size="sm"
                            disabled={!row.canRollback}
                            onClick={() => setConfirm({ kind: "rollback", item })}
                          >
                            <RotateCcw className="size-3.5" aria-hidden="true" />
                            {t.workspaceRollbackBtn}
                          </Button>
                        )}
                        <Button
                          variant="ghost"
                          size="sm"
                          className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                          disabled={!row.canDelete}
                          onClick={() => setConfirm({ kind: "delete", item })}
                        >
                          <Trash2 className="size-3.5" aria-hidden="true" />
                          {t.workspaceDeleteBtn}
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </>
        )}
      </CardContent>

      {/* Diff Preview Dialog */}
      <DialogRoot
        open={preview !== null}
        onOpenChange={(open) => {
          if (!open && !busy) closeDiff();
        }}
      >
        <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t.workspaceDiffTitle}</DialogTitle>
            {preview && (
              <DialogDescription className="font-mono text-xs">
                {preview.projectionId}
                {selected?.item.local_path ? ` · ${selected.item.local_path}` : ""}
              </DialogDescription>
            )}
          </DialogHeader>

          {preview && (
            <div className="flex flex-col gap-3">
              {busy && (
                <div role="status" className="text-xs text-muted-foreground">
                  {m.pending}
                </div>
              )}
              {preview.status === "loading" && (
                <div className="flex flex-col gap-2 py-4">
                  <Skeleton className="h-8 w-full" />
                  <Skeleton className="h-16 w-full" />
                </div>
              )}
              {preview.status === "error" && (
                <div
                  role="alert"
                  className="flex items-center justify-between gap-3 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2.5 text-xs text-destructive"
                >
                  <span>{preview.error?.message || m.badData}</span>
                  <Button variant="outline" size="sm" onClick={() => void showDiff(preview.projectionId)}>
                    {m.retry}
                  </Button>
                </div>
              )}
              {preview.status === "ready" && preview.data && (
                <>
                  {selected?.canApply && (
                    <p className="text-xs text-muted-foreground">{m.applyImpact}</p>
                  )}
                  {selected?.conflicted && preview.data.conflicts.length === 0 && (
                    <Badge variant="destructive">{m.conflict}</Badge>
                  )}
                  {!busy && !selected?.canApply && !selected?.conflicted && preview.data.diffs.length > 0 && (
                    <div
                      role="alert"
                      className="rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300"
                    >
                      {m.changed}
                    </div>
                  )}
                  <DiffChangesList result={preview.data} />
                </>
              )}
            </div>
          )}

          <DialogFooter>
            <Button variant="outline" disabled={busy} onClick={closeDiff}>
              {m.close}
            </Button>
            <Button
              disabled={!selected?.canApply || busy}
              onClick={() => void applyProjection()}
            >
              {t.workspaceApplyBtn}
            </Button>
          </DialogFooter>
        </DialogContent>
      </DialogRoot>

      {/* Confirmation AlertDialog */}
      <AlertDialog
        open={confirm !== null}
        onOpenChange={(open) => {
          if (!open && !busy) setConfirm(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{confirmMeta?.title}</AlertDialogTitle>
            <AlertDialogDescription asChild>
              <div className="flex flex-col gap-2 text-sm text-muted-foreground">
                {confirm && confirm.kind !== "gc" && (
                  <code className="w-fit rounded bg-secondary px-1.5 py-0.5 font-mono text-xs text-foreground">
                    {confirm.item.projection_id}
                  </code>
                )}
                <span>{confirmMeta?.description}</span>
              </div>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy}>{t.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={busy}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={(e) => {
                e.preventDefault();
                if (confirm) void submitConfirmation(confirm);
              }}
            >
              {confirmMeta?.label}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

/** Pure shadcn/ui workspace projection storage card (policy editor lives in FederationView). */
export function WorkspaceStorageCard({ online, compact = false }: WorkspaceStorageCardProps) {
  const desktop = useDesktop();
  return (
    <StoragePanelInner
      key={desktop.scopeId}
      online={online && desktop.online}
      scopeId={desktop.scopeId}
      compact={compact}
    />
  );
}
