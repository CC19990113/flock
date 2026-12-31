import { useState, useSyncExternalStore } from "react";
import { Ban, RefreshCw, RotateCcw } from "lucide-react";
import { Popover } from "radix-ui";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Inbox } from "../features/inbox/Inbox";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type { ShellProps } from "./routes";
import { shellMessages } from "./shellMessages";
import styles from "./shell.module.css";

export function Queue({ model }: ShellProps) {
  const { resolvedLocale } = usePreferences();
  return (
    <>
      <Inbox model={model} locale={resolvedLocale} />
      {model.pendingDeliveriesCount > 0 && <DeliveryQueue model={model} />}
    </>
  );
}

function DeliveryQueue({ model }: ShellProps) {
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
          className="inline-flex h-6 cursor-pointer items-center rounded-full bg-secondary px-2.5 text-[11px] font-medium text-secondary-foreground transition-colors hover:bg-secondary/80"
          title={t.app.queueTooltip}
        >
          {fmt(t.app.queuedCount, { count: pendingDeliveriesCount })}
        </button>
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          aria-label={shellMessages[resolvedLocale].queue}
          className={`z-[1100] w-[360px] max-w-[calc(100vw-24px)] overflow-hidden rounded-xl border border-border bg-popover text-popover-foreground shadow-xl ${styles.queue}`}
          sideOffset={8}
          align="end"
        >
          <div className="flex items-center justify-between border-b border-border px-3.5 py-2.5 text-xs font-semibold">
            <span>{t.app.queuePopoverTitle}</span>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 gap-1 px-2 text-xs"
              onClick={() => void refreshAll()}
            >
              <RefreshCw size={11} />
              {t.app.queueRefresh}
            </Button>
          </div>
          {queueAttentionDeliveries.length === 0 ? (
            <div className="px-4 py-8 text-center text-xs text-muted-foreground">{t.app.queueEmpty}</div>
          ) : (
            <div className="max-h-80 divide-y divide-border overflow-y-auto">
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
                  <div key={d.id} className="space-y-2 px-3.5 py-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className={`font-mono text-xs text-foreground ${styles.queueRoute}`}>
                        @{d.from_peer} → @{d.target_peer}
                      </span>
                      <Badge
                        variant={d.status === "failed" ? "destructive" : "secondary"}
                        className="text-[10px]"
                      >
                        {t.rooms.deliveryStatus[d.status] ?? d.status}
                      </Badge>
                    </div>
                    {d.last_error && (
                      <div className="break-words rounded-md bg-destructive/10 px-2 py-1 text-[11px] text-destructive">{d.last_error}</div>
                    )}
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        className="h-6 px-2 text-[11px]"
                        onClick={() => {
                          navigate({ tab: "rooms", roomId: d.room_id, messageId: d.message_id });
                          setQueuePopoverOpen(false);
                        }}
                      >
                        {t.app.queueOpenRoom}
                      </Button>
                      {canCancel && (
                        <Button
                          type="button"
                          variant="destructive"
                          size="sm"
                          className="h-6 gap-1 px-2 text-[11px]"
                          disabled={busy}
                          onClick={() => run(d.id, handleCancelDelivery)}
                        >
                          <Ban size={11} />
                          {t.app.queueCancel}
                        </Button>
                      )}
                      {canRetry && (
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          className="h-6 gap-1 px-2 text-[11px]"
                          disabled={busy}
                          onClick={() => run(d.id, handleRetryDelivery)}
                        >
                          <RotateCcw size={11} />
                          {t.app.queueRetry}
                        </Button>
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
