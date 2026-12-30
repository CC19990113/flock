import { useMemo, useState } from "react";
import { ChevronDown, ChevronUp, X } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import type { DeliveryRecord } from "../../../../types";
import type { ComposerV2Messages } from "./messages";
import { summarizeDeliveries, type ComposerV2Peer } from "./model";

export interface DeliveryStripProps {
  roomId?: string;
  deliveries: readonly DeliveryRecord[];
  peers: readonly ComposerV2Peer[];
  sending: boolean;
  messages: ComposerV2Messages;
}

function statusDotClass(status: DeliveryRecord["status"]): string {
  switch (status) {
    case "failed":
      return "bg-destructive";
    case "waiting_idle":
    case "remote_waiting":
      return "bg-amber-400";
    case "dispatched":
      return "bg-[#4f5ee8]";
    case "delivered":
      return "bg-emerald-500";
    default:
      return "bg-[#a855f7]";
  }
}

export function DeliveryStrip({
  roomId = "",
  deliveries,
  peers,
  sending,
  messages,
}: DeliveryStripProps) {
  const [expanded, setExpanded] = useState(false);
  const [dismissedKey, setDismissedKey] = useState<string | null>(null);
  const summary = summarizeDeliveries(deliveries);
  const isActive = sending || summary.active > 0;
  const isFailedOnly = !isActive && summary.failed > 0;

  const failureSignature = useMemo(() => {
    if (!isFailedOnly) return "";
    const failedIds = summary.items
      .filter((item) => item.status === "failed")
      .map((item) => item.id)
      .sort()
      .join(",");
    return `${roomId}::${failedIds}`;
  }, [isFailedOnly, roomId, summary.items]);

  const isDismissed = isFailedOnly && failureSignature !== "" && dismissedKey === failureSignature;
  const hasVisibleRow = isActive || (isFailedOnly && !isDismissed);

  if (!hasVisibleRow) return null;

  const peerName = (peerId: string) =>
    peers.find((peer) => peer.id === peerId)?.display_name?.trim() || peerId;

  let label: string;
  if (isActive) {
    const segments: string[] = [];
    if (summary.queued > 0) segments.push(`${summary.queued} ${messages.deliveriesQueued}`);
    if (summary.waiting > 0) segments.push(`${summary.waiting} ${messages.deliveriesWaiting}`);
    if (summary.dispatched > 0) segments.push(`${summary.dispatched} ${messages.deliveriesDispatched}`);
    if (summary.failed > 0) segments.push(`${summary.failed} ${messages.deliveriesFailed}`);
    label = segments.length > 0
      ? `${messages.deliveriesSending} · ${segments.join(" · ")}`
      : messages.sending;
  } else {
    label = `${messages.deliveriesIssue} · ${summary.failed}`;
  }

  return (
    <div
      className={cn(
        "relative overflow-hidden rounded-t-2xl border-b border-border/50",
        isFailedOnly && "bg-destructive/[0.06]",
      )}
    >
      {isActive && (
        <div
          aria-hidden="true"
          className="h-[2px] w-full overflow-hidden"
        >
          <div className="h-full w-full animate-pulse bg-gradient-to-r from-[#4f5ee8] via-[#a855f7] to-[#4f5ee8]" />
        </div>
      )}

      <div className="flex h-7 items-center gap-1 px-3.5">
        {summary.items.length > 0 ? (
          <button
            type="button"
            onClick={() => setExpanded((prev) => !prev)}
            aria-expanded={expanded}
            aria-label={expanded ? messages.deliveriesCollapse : messages.deliveriesExpand}
            className="flex min-w-0 flex-1 items-center justify-between gap-2 text-[11px] text-muted-foreground transition-colors hover:text-foreground"
          >
            <span className="flex min-w-0 items-center gap-1.5">
              {isFailedOnly && (
                <span aria-hidden="true" className="h-1.5 w-1.5 shrink-0 rounded-full bg-destructive" />
              )}
              <span
                className={cn(
                  "truncate font-medium",
                  isFailedOnly && "text-destructive",
                )}
              >
                {label}
              </span>
            </span>
            {expanded ? (
              <ChevronUp className="h-3 w-3 shrink-0" aria-hidden="true" />
            ) : (
              <ChevronDown className="h-3 w-3 shrink-0" aria-hidden="true" />
            )}
          </button>
        ) : (
          <div className="flex min-w-0 flex-1 items-center gap-1.5 text-[11px] font-medium text-muted-foreground">
            <span className="truncate">{label}</span>
          </div>
        )}

        {isFailedOnly && (
          <button
            type="button"
            aria-label={messages.deliveriesDismiss}
            onClick={() => {
              setExpanded(false);
              setDismissedKey(failureSignature);
            }}
            className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-destructive/10 hover:text-foreground"
          >
            <X className="h-3 w-3" aria-hidden="true" />
          </button>
        )}
      </div>

      {expanded && summary.items.length > 0 && (
        <div className="max-h-40 overflow-y-auto px-3 pb-2.5 pt-0.5">
          <div className="flex flex-col gap-1.5">
            {summary.items.map((item) => {
              const detail = item.last_error || item.wait_reason;
              return (
                <div
                  key={item.id}
                  className="flex flex-col gap-1 rounded-lg bg-secondary/45 px-2.5 py-1.5 text-[11px]"
                >
                  <div className="flex min-w-0 items-center gap-1.5">
                    <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", statusDotClass(item.status))} />
                    <span className="truncate font-medium text-foreground">{peerName(item.target_peer)}</span>
                    <span className="shrink-0 text-muted-foreground">{item.status}</span>
                    {item.model && (
                      <Badge variant="outline" className="h-4 shrink-0 rounded px-1 py-0 text-[9px] font-normal text-muted-foreground">
                        {item.model}
                      </Badge>
                    )}
                  </div>
                  {detail && (
                    <p
                      className={cn(
                        "line-clamp-2 break-words pl-3 text-[11px] leading-snug",
                        item.status === "failed" ? "text-destructive" : "text-muted-foreground",
                      )}
                      title={detail}
                    >
                      {detail}
                    </p>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
