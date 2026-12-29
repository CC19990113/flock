import { useState } from "react";
import { ChevronDown, ChevronUp } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import type { DeliveryRecord } from "../../../../types";
import type { ComposerV2Messages } from "./messages";
import { summarizeDeliveries, type ComposerV2Peer } from "./model";

export interface DeliveryStripProps {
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
  deliveries,
  peers,
  sending,
  messages,
}: DeliveryStripProps) {
  const [expanded, setExpanded] = useState(false);
  const summary = summarizeDeliveries(deliveries);
  const isActive = sending || summary.active > 0;
  const hasVisibleRow = isActive || summary.failed > 0;

  if (!hasVisibleRow) return null;

  const peerName = (peerId: string) =>
    peers.find((peer) => peer.id === peerId)?.display_name?.trim() || peerId;

  const segments: string[] = [];
  if (summary.queued > 0) segments.push(`${summary.queued} ${messages.deliveriesQueued}`);
  if (summary.waiting > 0) segments.push(`${summary.waiting} ${messages.deliveriesWaiting}`);
  if (summary.dispatched > 0) segments.push(`${summary.dispatched} ${messages.deliveriesDispatched}`);
  if (summary.failed > 0) segments.push(`${summary.failed} ${messages.deliveriesFailed}`);

  const label = segments.length > 0
    ? `${messages.deliveriesSending} · ${segments.join(" · ")}`
    : messages.sending;

  return (
    <div className="relative">
      <div
        aria-hidden="true"
        className={cn(
          "h-[2px] w-full overflow-hidden rounded-t-2xl",
          isActive ? "opacity-100" : "opacity-60",
        )}
      >
        <div
          className={cn(
            "h-full w-full",
            isActive
              ? "animate-pulse bg-gradient-to-r from-[#4f5ee8] via-[#a855f7] to-[#4f5ee8]"
              : "bg-destructive/70",
          )}
        />
      </div>

      {summary.items.length > 0 ? (
        <button
          type="button"
          onClick={() => setExpanded((prev) => !prev)}
          aria-expanded={expanded}
          aria-label={expanded ? messages.deliveriesCollapse : messages.deliveriesExpand}
          className="flex h-6 w-full items-center justify-between gap-2 px-3.5 text-[11px] text-muted-foreground transition-colors hover:text-foreground"
        >
          <span className="truncate font-medium">{label}</span>
          {expanded ? (
            <ChevronUp className="h-3 w-3 shrink-0" aria-hidden="true" />
          ) : (
            <ChevronDown className="h-3 w-3 shrink-0" aria-hidden="true" />
          )}
        </button>
      ) : (
        <div className="flex h-6 items-center px-3.5 text-[11px] font-medium text-muted-foreground">
          {label}
        </div>
      )}

      {expanded && summary.items.length > 0 && (
        <div className="max-h-36 overflow-y-auto border-b border-border/50 px-3 pb-2">
          <div className="flex flex-col gap-1">
            {summary.items.map((item) => (
              <div
                key={item.id}
                className="flex items-center justify-between gap-2 rounded-md bg-secondary/45 px-2 py-1 text-[11px]"
              >
                <div className="flex min-w-0 items-center gap-1.5">
                  <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", statusDotClass(item.status))} />
                  <span className="truncate font-medium text-foreground">{peerName(item.target_peer)}</span>
                  <span className="truncate text-muted-foreground">{item.status}</span>
                  {item.model && (
                    <Badge variant="outline" className="h-4 rounded px-1 py-0 text-[9px] font-normal text-muted-foreground">
                      {item.model}
                    </Badge>
                  )}
                </div>
                {(item.wait_reason || item.last_error) && (
                  <span
                    className={cn(
                      "max-w-[45%] truncate text-[10px]",
                      item.status === "failed" ? "text-destructive" : "text-muted-foreground",
                    )}
                    title={item.last_error || item.wait_reason || undefined}
                  >
                    {item.last_error || item.wait_reason}
                  </span>
                )}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
