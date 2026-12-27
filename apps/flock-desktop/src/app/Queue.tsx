import { useState, useSyncExternalStore } from "react";
import { Ban, RefreshCw, RotateCcw } from "lucide-react";
import { Popover } from "radix-ui";
import { toast } from "sonner";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type { ShellProps } from "./routes";
import { shellMessages } from "./shellMessages";
import styles from "./shell.module.css";

export function Queue({ model }: ShellProps) {
  const { t, resolvedLocale } = usePreferences();
  const [queuePopoverOpen, setQueuePopoverOpen] = useState(false);
  const { pendingDeliveriesCount, refreshAll, queueAttentionDeliveries, deliveryLock,
    navigate, handleCancelDelivery, handleRetryDelivery, online, sleeping } = model;
  const pending = useSyncExternalStore(deliveryLock.subscribe, deliveryLock.getSnapshot, deliveryLock.getSnapshot);
  function run(id: string, action: (id: string) => Promise<void>) {
    void deliveryLock.run(id, action).catch(err => toast.error(String(err)));
  }
  return (
    <Popover.Root open={queuePopoverOpen} onOpenChange={setQueuePopoverOpen}>
      <Popover.Trigger asChild>
        <button
          type="button"
          className="metric-pill metric-pill-btn"
          title={t.app.queueTooltip}
        >
          {fmt(t.app.queuedCount, { count: pendingDeliveriesCount })}
        </button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          aria-label={shellMessages[resolvedLocale].queue}
          className={`queue-popover ${styles.queue}`}
          sideOffset={8}
          align="end"
        >
          <div className="queue-popover-head">
            <span>{t.app.queuePopoverTitle}</span>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void refreshAll()}
            >
              <RefreshCw size={11} />
              {t.app.queueRefresh}
            </button>
          </div>
          {queueAttentionDeliveries.length === 0 ? (
            <div className="queue-popover-empty">{t.app.queueEmpty}</div>
          ) : (
            <div className="queue-popover-list">
              {queueAttentionDeliveries.map((d) => {
                const canCancel =
                  d.status === "queued" ||
                  d.status === "waiting_idle" ||
                  d.status === "debouncing" ||
                  d.status === "dispatched";
                const canRetry =
                  d.status === "failed" || d.status === "cancelled";
                const busy = !online || sleeping || pending.has(d.id);
                return (
                  <div key={d.id} className="queue-popover-row">
                    <div className="queue-popover-row-top">
                      <span className={`mono ${styles.queueRoute}`}>
                        @{d.from_peer} → @{d.target_peer}
                      </span>
                      <span
                        className={`pill ${
                          d.status === "failed"
                            ? "red"
                            : d.status === "cancelled"
                              ? "slate"
                              : "blue"
                        }`}
                      >
                        {t.rooms.deliveryStatus[d.status] ?? d.status}
                      </span>
                    </div>
                    {d.last_error && (
                      <div className="queue-popover-err">{d.last_error}</div>
                    )}
                    <div className="queue-popover-actions">
                      <button
                        type="button"
                        className="btn btn-sm"
                        onClick={() => {
                          navigate({ tab: "rooms", roomId: d.room_id, messageId: d.message_id });
                          setQueuePopoverOpen(false);
                        }}
                      >
                        {t.app.queueOpenRoom}
                      </button>
                      {canCancel && (
                        <button
                          type="button"
                          className="btn btn-danger btn-sm"
                          disabled={busy}
                          onClick={() => run(d.id, handleCancelDelivery)}
                        >
                          <Ban size={11} />
                          {t.app.queueCancel}
                        </button>
                      )}
                      {canRetry && (
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={busy}
                          onClick={() => run(d.id, handleRetryDelivery)}
                        >
                          <RotateCcw size={11} />
                          {t.app.queueRetry}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
