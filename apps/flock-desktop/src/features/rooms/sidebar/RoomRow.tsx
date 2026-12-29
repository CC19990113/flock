import { memo } from "react";
import { Pin, PinOff } from "lucide-react";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import type { PeerStatusSummary, Room } from "@/types";
import {
  formatCompactTime,
  getRoomAgentSummary,
  type RoomStatusTone,
} from "./model";
import type { SidebarMessages } from "./messages";
import { RoomStatusDot } from "./RoomStatusDot";

export interface RoomRowProps {
  room: Room;
  active: boolean;
  pinned: boolean;
  highlighted?: boolean;
  statusTone: RoomStatusTone;
  locale: string;
  labels: SidebarMessages;
  peerLookup: ReadonlyMap<string, PeerStatusSummary>;
  peerAvatars?: Readonly<Record<string, string>>;
  onSelect: (roomId: string) => void;
  onTogglePin: (roomId: string) => void;
}

export const RoomRow = memo(function RoomRow({
  room,
  active,
  pinned,
  highlighted = false,
  statusTone,
  locale,
  labels,
  peerLookup,
  peerAvatars,
  onSelect,
  onTogglePin,
}: RoomRowProps) {
  const title = room.title?.trim() || labels.untitledRoom;
  const compactTime = formatCompactTime(room.updated_at, locale);
  const agents = getRoomAgentSummary(room, peerLookup, 3);
  const pinLabel = pinned ? labels.unpinRoom : labels.pinRoom;

  return (
    <div
      className={cn(
        "group relative flex items-center rounded-lg transition-colors duration-150",
        "content-visibility-auto",
        active
          ? "bg-primary/[0.11] text-foreground shadow-[inset_0_0_0_1px_hsl(var(--primary)/0.22)]"
          : "text-foreground/90 hover:bg-muted/70",
        highlighted &&
          "ring-2 ring-primary/60 ring-offset-1 ring-offset-sidebar animate-[pulse_1.2s_ease-in-out_2]",
      )}
      style={{ contentVisibility: "auto", containIntrinsicSize: "0 52px" }}
    >
      <button
        type="button"
        data-room-id={room.id}
        data-room-row=""
        aria-current={active ? "page" : undefined}
        onClick={() => onSelect(room.id)}
        className={cn(
          "room-list-item flex w-full min-w-0 flex-col gap-1 rounded-lg px-2.5 py-2 text-left",
          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50",
        )}
      >
        {/* Row 1: 4-color status dot + bold truncated title + compact timestamp */}
        <div className="flex w-full min-w-0 items-center gap-2">
          <RoomStatusDot tone={statusTone} labels={labels} />
          <span
            className={cn(
              "min-w-0 flex-1 truncate text-[13px] leading-tight tracking-[-0.01em]",
              active ? "font-semibold text-foreground" : "font-medium text-foreground/90",
              room.archived && "text-muted-foreground",
            )}
            title={title}
          >
            {title}
          </span>
          {pinned && (
            <Pin
              aria-hidden="true"
              className="h-3 w-3 shrink-0 text-primary/75 group-hover:hidden"
            />
          )}
          {compactTime && (
            <time
              dateTime={new Date(room.updated_at).toISOString()}
              className="shrink-0 text-[11px] leading-none tabular-nums text-muted-foreground group-hover:opacity-0"
            >
              {compactTime}
            </time>
          )}
        </div>

        {/* Row 2: Stacked agent avatars (max 3 + +N) + short agent label. NO room_id! */}
        <div
          className="flex w-full min-w-0 items-center justify-start gap-2"
          style={{ paddingLeft: 18 }}
        >
          {agents.visibleIds.length > 0 ? (
            <>
              <span
                data-avatar-stack=""
                className="flex shrink-0 items-center justify-start"
                aria-hidden="true"
              >
                {agents.visibleIds.map((peerId, index) => {
                  const peer = peerLookup.get(peerId);
                  return (
                    <span
                      key={peerId}
                      style={{ marginLeft: index === 0 ? 0 : -6 }}
                      className="inline-flex h-[18px] w-[18px] shrink-0 items-center justify-center overflow-hidden rounded-full bg-card ring-[1.5px] ring-sidebar"
                    >
                      <PeerAvatar
                        peerId={peerId}
                        harnessKind={peer?.harness_kind}
                        avatarUrl={peerAvatars?.[peerId]}
                        size={16}
                      />
                    </span>
                  );
                })}
                {agents.overflowCount > 0 && (
                  <span
                    style={{ marginLeft: -6 }}
                    className="inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center rounded-full bg-secondary px-1 text-[9px] font-semibold tabular-nums text-muted-foreground ring-[1.5px] ring-sidebar"
                  >
                    +{agents.overflowCount}
                  </span>
                )}
              </span>
              <span className="min-w-0 flex-1 truncate text-left text-[11px] leading-none text-muted-foreground">
                {agents.shortLabel}
              </span>
            </>
          ) : (
            <span className="text-[11px] leading-none text-muted-foreground/75">
              {labels.noAgents}
            </span>
          )}
        </div>
      </button>

      {/* Hover pin/unpin action aligned over timestamp slot */}
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            aria-label={pinLabel}
            aria-pressed={pinned}
            onClick={(event) => {
              event.stopPropagation();
              onTogglePin(room.id);
            }}
            className={cn(
              "absolute right-1.5 top-1.5 h-6 w-6 rounded-md text-muted-foreground",
              "opacity-0 transition-opacity duration-100 hover:bg-background/80 hover:text-foreground",
              "focus-visible:opacity-100 group-hover:opacity-100",
              pinned && "text-primary",
            )}
          >
            {pinned ? (
              <PinOff className="h-3.5 w-3.5" aria-hidden="true" />
            ) : (
              <Pin className="h-3.5 w-3.5" aria-hidden="true" />
            )}
          </Button>
        </TooltipTrigger>
        <TooltipContent side="right" className="text-xs">
          {pinLabel}
        </TooltipContent>
      </Tooltip>
    </div>
  );
});
