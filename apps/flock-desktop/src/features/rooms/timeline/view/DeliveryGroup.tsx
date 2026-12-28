import { useState, useSyncExternalStore } from "react";
import { RotateCcw, X } from "lucide-react";
import { Badge, Button, type BadgeProps } from "../../../../components/ui";
import { usePreferences } from "../../../../PreferencesContext";
import { fmt } from "../../../../i18n";
import { useDesktop, type LegacyPageProps } from "../../../../runtime";
import type { DeliveryRecord, DeliveryStatus } from "../../../../types";
import type { createDeliveryLock } from "../model";
import { roomMessages } from "./messages";
import styles from "./Timeline.module.css";

const tone: Record<DeliveryStatus, BadgeProps["tone"]> = {
  queued: "neutral", waiting_idle: "warning", debouncing: "neutral", dispatched: "info",
  remote_waiting: "warning", delivered: "success", failed: "danger", cancelled: "neutral",
};

export type DeliveryActions = Pick<LegacyPageProps["rooms"], "onCancelDelivery" | "onRetryDelivery"> & {
  lock: ReturnType<typeof createDeliveryLock>;
};

export function groupDeliveries(roomId: string, rows: readonly DeliveryRecord[]) {
  const unique = new Map<string, DeliveryRecord>();
  for (const row of rows) {
    if (row.room_id !== roomId) continue;
    const previous = unique.get(row.id);
    if (!previous || (Number.isFinite(row.updated_at) &&
        (!Number.isFinite(previous.updated_at) || row.updated_at >= previous.updated_at))) {
      unique.set(row.id, row);
    }
  }
  const groups = new Map<string, DeliveryRecord[]>();
  for (const row of unique.values()) {
    const group = groups.get(row.message_id);
    if (group) group.push(row);
    else groups.set(row.message_id, [row]);
  }
  return groups;
}

export function DeliveryGroup({ records, actions }: {
  records: readonly DeliveryRecord[];
  actions: DeliveryActions;
}) {
  return <ul className={styles.deliveries}>
    {records.map(record => <Delivery key={record.id} record={record} actions={actions} />)}
  </ul>;
}

function Delivery({ record, actions }: { record: DeliveryRecord; actions: DeliveryActions }) {
  const { t, resolvedLocale } = usePreferences();
  const { online, sleeping } = useDesktop();
  const labels = roomMessages[resolvedLocale];
  const { id, status, target_peer, last_error, attempts, remote_status } = record;
  const reason = record.remote_wait_reason || record.wait_reason;
  const { lock } = actions;
  const pending = useSyncExternalStore(lock.subscribe, lock.getSnapshot, lock.getSnapshot);
  const [failure, setFailure] = useState<{ status: DeliveryStatus; time: number; message: string } | null>(null);
  const retry = status === "failed" || status === "cancelled";
  const cancel = status === "queued" || status === "waiting_idle" ||
    status === "debouncing" || status === "dispatched";
  const action = retry ? actions.onRetryDelivery : cancel ? actions.onCancelDelivery : undefined;
  const disabled = !online || sleeping;
  async function run() {
    if (!action || disabled || lock.isBusy(id)) return;
    setFailure(null);
    try {
      await lock.run(id, action);
    } catch (error) {
      setFailure({ status, time: record.updated_at,
        message: error instanceof Error && error.message ? error.message : labels.actionFailed });
    }
  }
  return (
    <li data-delivery-id={id}>
      <div className={styles.line}>
        <strong>@{target_peer}</strong>
        <Badge tone={tone[status]}>{t.rooms.deliveryStatus[status]}</Badge>
        {remote_status && <Badge tone={tone[remote_status]}>
          {t.roster.remoteBadge} · {t.rooms.deliveryStatus[remote_status]}
        </Badge>}
        {action && <Button
          variant="ghost" disabled={disabled} busy={pending.has(id)}
          title={disabled ? labels.offline : undefined} onClick={() => void run()}
        >
          {retry ? <RotateCcw size={14} aria-hidden /> : <X size={14} aria-hidden />}
          {retry ? t.rooms.retryDeliveryTitle : t.rooms.cancelDeliveryTitle}
        </Button>}
      </div>
      {failure?.status === status && failure.time === record.updated_at &&
        <div role="alert" className={styles.error}>{failure.message}</div>}
      {last_error && <div className={styles.error}>{fmt(t.rooms.deliveryTooltipError, { error: last_error })}</div>}
      {reason && <div>{fmt(t.rooms.deliveryTooltipWaitReason, { reason })}</div>}
      <details>
        <summary>{labels.diagnostics}</summary>
        <code>{id}</code> · {fmt(t.rooms.deliveryTooltipAttempts, { attempts })}
        {record.target_session && <div>{record.target_session}</div>}
        {record.remote_delivery_id && <div>{record.remote_delivery_id}</div>}
      </details>
    </li>
  );
}
