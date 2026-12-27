import { Copy, GitCompare, RotateCcw, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { formatBytes } from "../../../../api";
import { Badge, Button, IconButton, ProgressBar, Toolbar } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { ProjectionStorageItem, ProjectionStorageSummary } from "../../../../types";
import type { selectProjectionState } from "../model";
import { storageMessages } from "./messages";
import styles from "./storage.module.css";

export type ProjectionRow = ReturnType<typeof selectProjectionState>["rows"][number];

function PathLine({ path, label }: { path: string; label: string }) {
  const { t, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  async function copy() {
    try {
      await navigator.clipboard.writeText(path);
      toast.success(t.federation.copiedToast);
    } catch {
      toast.error(m.copyFailed);
    }
  }
  return (
    <div className={styles.path}>
      {label && <span>{label}</span>}
      <code>{path}</code>
      <IconButton variant="ghost" aria-label={fmt(m.copy, { path })} onClick={copy}>
        <Copy size={15} aria-hidden />
      </IconButton>
    </div>
  );
}

export function Usage({ summary }: { summary: ProjectionStorageSummary }) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const { total_bytes: used, quota_total_bytes: quota } = summary;
  const percent = quota > 0 ? Math.round(100 * used / quota) : null;
  return (
    <div className={styles.usage}>
      <div className={styles.line}>
        <strong>{t.workspaceTotalUsageLabel}</strong>
        <span>{formatBytes(used)} / {formatBytes(quota)}</span>
        {percent !== null && <strong>{percent}%</strong>}
        {used > quota && <Badge tone="warning">{m.over}</Badge>}
      </div>
      {quota > 0 && <ProgressBar aria-label={t.workspaceTotalUsageLabel} value={used} max={quota} />}
      <details>
        <summary>{m.locations}</summary>
        <PathLine path={summary.root_path} label={t.workspaceSandboxRootLabel} />
        <PathLine path={summary.blob_cache_path}
          label={t.workspaceBlobCacheLabel + " (" + formatBytes(summary.blob_cache_bytes) + ")"} />
      </details>
    </div>
  );
}

interface ListProps {
  rows: ProjectionRow[];
  onDiff: (id: string, trigger: HTMLButtonElement) => void;
  onConfirm: (kind: "delete" | "rollback", item: ProjectionStorageItem) => void;
}

function attention(row: ProjectionRow) {
  return row.conflicted || row.missingPath || row.expired || !!row.item.last_error || row.item.status === "failed";
}

export function StorageList({ rows, onDiff, onConfirm }: ListProps) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const sorted = [...rows].sort((a, b) => Number(attention(b)) - Number(attention(a)));
  return (
    <ul className={styles.list} aria-label={m.projections}>
      {sorted.map(row => {
        const { item, expired, missingPath, conflicted } = row;
        const { projection_id: id, status, expires_at: expires } = item;
        const tone = status === "failed" || conflicted ? "danger" : attention(row) ? "warning" :
          status === "ready" || status === "applied" ? "success" : "info";
        return (
          <li key={id} className={styles.row}>
            <div className={styles.line}>
              <strong className={styles.id}>{id}</strong>
              <Badge>{m[item.role]}</Badge>
              <Badge tone={tone}>{Object.hasOwn(m.statuses, status) ? m.statuses[status] : status}</Badge>
              <span>{formatBytes(item.size_bytes)} · {item.file_count} {t.workspaceFilesUnit}</span>
            </div>
            <div className={styles.line}>
              <Badge tone={missingPath ? "danger" : "neutral"}>{missingPath ? m.missing : m.exists}</Badge>
              <Badge tone={expired ? "warning" : "neutral"}>
                {expires == null ? (expired ? m.statuses.expired : m.noExpiry) :
                  fmt(expired ? m.expiredAt : m.expires, { time: new Date(expires).toLocaleString(resolvedLocale) })}
              </Badge>
              {conflicted && <Badge tone="danger">{m.conflict}</Badge>}
            </div>
            {item.last_error && <div className={styles.error}>{m.lastError} · {item.last_error}</div>}
            {item.local_path && <PathLine path={item.local_path} label="" />}
            <Toolbar aria-label={id}>
              {item.role === "origin" && (
                <Button disabled={!row.canDiff} onClick={event => onDiff(id, event.currentTarget)}>
                  <GitCompare size={15} aria-hidden />{t.workspaceDiffBtn}
                </Button>
              )}
              {item.role === "origin" && item.last_backup_dir && (
                <Button disabled={!row.canRollback} onClick={() => onConfirm("rollback", item)}>
                  <RotateCcw size={15} aria-hidden />{t.workspaceRollbackBtn}
                </Button>
              )}
              <Button variant="danger" disabled={!row.canDelete} onClick={() => onConfirm("delete", item)}>
                <Trash2 size={15} aria-hidden />{t.workspaceDeleteBtn}
              </Button>
            </Toolbar>
          </li>
        );
      })}
    </ul>
  );
}
