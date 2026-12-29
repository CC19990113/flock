import { cn } from "@/lib/utils";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import type { RoomStatusTone } from "./model";
import type { SidebarMessages } from "./messages";

export interface RoomStatusDotProps {
  tone: RoomStatusTone;
  labels: Pick<
    SidebarMessages,
    "statusApproval" | "statusError" | "statusRunning" | "statusIdle"
  >;
  className?: string;
  showTooltip?: boolean;
}

const TONE_CLASS: Record<RoomStatusTone, string> = {
  approval: "bg-sky-500 shadow-[0_0_0_3px_rgba(56,189,248,0.22)]",
  error: "bg-rose-500 shadow-[0_0_0_3px_rgba(244,63,94,0.2)]",
  running: "bg-amber-500 shadow-[0_0_0_3px_rgba(245,158,11,0.2)]",
  idle: "bg-emerald-500/85",
};

const TONE_RING_CLASS: Partial<Record<RoomStatusTone, string>> = {
  approval: "animate-ping bg-sky-400/55",
  running: "animate-pulse bg-amber-400/45",
};

export function getStatusLabel(
  tone: RoomStatusTone,
  labels: RoomStatusDotProps["labels"],
): string {
  switch (tone) {
    case "approval":
      return labels.statusApproval;
    case "error":
      return labels.statusError;
    case "running":
      return labels.statusRunning;
    case "idle":
      return labels.statusIdle;
  }
}

export function RoomStatusDot({
  tone,
  labels,
  className,
  showTooltip = true,
}: RoomStatusDotProps) {
  const label = getStatusLabel(tone, labels);
  const dot = (
    <span
      role="status"
      aria-label={label}
      data-status-tone={tone}
      className={cn(
        "relative inline-flex h-2.5 w-2.5 shrink-0 items-center justify-center",
        className,
      )}
    >
      {TONE_RING_CLASS[tone] && (
        <span
          aria-hidden="true"
          className={cn(
            "absolute inline-flex h-2.5 w-2.5 rounded-full",
            TONE_RING_CLASS[tone],
          )}
        />
      )}
      <span
        aria-hidden="true"
        className={cn("relative inline-flex h-2 w-2 rounded-full", TONE_CLASS[tone])}
      />
    </span>
  );

  if (!showTooltip) return dot;

  return (
    <Tooltip>
      <TooltipTrigger asChild>{dot}</TooltipTrigger>
      <TooltipContent side="right" className="text-xs">
        {label}
      </TooltipContent>
    </Tooltip>
  );
}
