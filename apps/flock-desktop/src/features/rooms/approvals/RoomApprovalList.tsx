import { useMemo } from "react";
import { Chip } from "@heroui/react";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import type { PeerStatusSummary } from "@/types";
import { getApprovalLabels } from "./labels";
import { RoomApprovalCard } from "./RoomApprovalCard";
import type { ResolveApprovalHandler, RoomApproval } from "./types";

export interface RoomApprovalListProps {
  roomId: string;
  approvals: readonly RoomApproval[];
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  disabled?: boolean;
  /** Whether to show recently resolved approvals for closed-loop feedback. */
  showResolved?: boolean;
  onResolveApproval?: ResolveApprovalHandler;
  onOpenInApp?: (peerId: string, sessionId?: string | null) => void;
  className?: string;
}

export function RoomApprovalList({
  roomId,
  approvals,
  peers,
  peerAvatars,
  disabled = false,
  showResolved = true,
  onResolveApproval,
  onOpenInApp,
  className,
}: RoomApprovalListProps) {
  const { resolvedLocale } = usePreferences();
  const labels = getApprovalLabels(resolvedLocale);

  const visible = useMemo(() => {
    const scoped = approvals.filter((item) => item.room_id === roomId);
    const filtered = showResolved
      ? scoped
      : scoped.filter((item) => item.status === "pending");
    return [...filtered].sort((a, b) => {
      if (a.status === "pending" && b.status !== "pending") return -1;
      if (a.status !== "pending" && b.status === "pending") return 1;
      return a.created_at - b.created_at;
    });
  }, [approvals, roomId, showResolved]);

  const pendingCount = useMemo(
    () => visible.filter((item) => item.status === "pending").length,
    [visible],
  );

  if (visible.length === 0) return null;

  return (
    <section
      aria-label={labels.sectionTitle}
      data-room-approvals=""
      className={cn("flex w-full flex-col gap-2.5", className)}
    >
      {pendingCount > 0 && (
        <div className="flex items-center px-1">
          <Chip size="sm" variant="soft" color="accent" className="gap-1.5 px-2.5">
            <span
              aria-hidden="true"
              className="h-2 w-2 rounded-full bg-blue-500 shadow-[0_0_0_3px_rgba(59,130,246,0.2)]"
            />
            <Chip.Label className="text-xs font-medium text-blue-600 dark:text-blue-400">
              {labels.pendingCount.replace("{count}", String(pendingCount))}
            </Chip.Label>
          </Chip>
        </div>
      )}
      {visible.map((approval) => (
        <RoomApprovalCard
          key={approval.id}
          approval={approval}
          peers={peers}
          peerAvatars={peerAvatars}
          disabled={disabled}
          onResolveApproval={onResolveApproval}
          onOpenInApp={onOpenInApp}
        />
      ))}
    </section>
  );
}
