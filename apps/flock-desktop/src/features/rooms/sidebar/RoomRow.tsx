import { memo } from "react";
import { Archive, ArchiveRestore, Pin, PinOff, Trash2 } from "lucide-react";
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
  canEdit?: boolean;
  busy?: boolean;
  statusTone: RoomStatusTone;
  locale: string;
  labels: SidebarMessages;
  peerLookup: ReadonlyMap<string, PeerStatusSummary>;
  peerAvatars?: Readonly<Record<string, string>>;
  onSelect: (roomId: string) => void;
  onTogglePin: (roomId: string) => void;
  onToggleArchive?: (roomId: string, archived: boolean) => void;
  onRequestDelete?: (room: Room) => void;
}

export const RoomRow = memo(function RoomRow({
  room,
  active,
  pinned,
  highlighted = false,
  canEdit = true,
  busy = false,
  statusTone,
  locale,
  labels,
  peerLookup,
  peerAvatars,
  onSelect,
  onTogglePin,
  onToggleArchive,
  onRequestDelete,
}: RoomRowProps) {
  const title = room.title?.trim() || labels.untitledRoom;
  const compactTime = formatCompactTime(room.updated_at, locale);
  const agents = getRoomAgentSummary(room, peerLookup, 5);
  const fullAgentLabel = agents.allIds
    .map((id) => peerLookup.get(id)?.display_name?.trim() || id)
    .join(", ");
  const pinLabel = pinned ? labels.unpinRoom : labels.pinRoom;
  const archiveLabel = room.archived ? labels.unarchiveRoom : labels.archiveRoom;
  const actionCount = 1 + (onToggleArchive ? 1 : 0) + (onRequestDelete ? 1 : 0);
  const hoverPaddingClass =
    actionCount >= 3
      ? "group-hover:pr-[74px] group-focus-within:pr-[74px]"
      : actionCount === 2
        ? "group-hover:pr-[50px] group-focus-within:pr-[50px]"
        : "group-hover:pr-[26px] group-focus-within:pr-[26px]";

  return (
    <div
      className={cn(
        "group relative flex w-full min-w-0 items-center rounded-lg transition-colors duration-150",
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
        <div
          className={cn(
            "flex w-full min-w-0 items-center gap-2 transition-[padding-right] duration-100",
            hoverPaddingClass,
          )}
        >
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
              className="h-3 w-3 shrink-0 text-primary/75 group-hover:hidden group-focus-within:hidden"
            />
          )}
          {compactTime && (
            <time
              dateTime={new Date(room.updated_at).toISOString()}
              title={new Date(room.updated_at).toLocaleString(locale)}
              className="shrink-0 text-[11px] leading-none tabular-nums text-muted-foreground group-hover:hidden group-focus-within:hidden"
            >
              {compactTime}
            </time>
          )}
        </div>

        {/* Row 2: Stacked agent avatars only (max 5 + +N). NO room_id, NO text labels! */}
        <div
          className="flex w-full min-w-0 items-center justify-start gap-2"
          style={{ paddingLeft: 18 }}
        >
          {agents.visibleIds.length > 0 ? (
            <span
              data-avatar-stack=""
              role="img"
              aria-label={fullAgentLabel}
              title={fullAgentLabel}
              className="flex shrink-0 items-center justify-start"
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
          ) : (
            <span className="text-[11px] leading-none text-muted-foreground/75">
              {labels.noAgents}
            </span>
          )}
        </div>
      </button>

      {/* Hover action bar (Pin | Archive | Delete) aligned over timestamp slot */}
      <div className="pointer-events-none absolute right-1.5 top-1.5 flex items-center gap-0.5 rounded-md opacity-0 transition-opacity duration-100 group-hover:pointer-events-auto group-hover:opacity-100 group-focus-within:pointer-events-auto group-focus-within:opacity-100">
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              data-room-action="pin"
              aria-label={pinLabel}
              aria-pressed={pinned}
              onClick={(event) => {
                event.stopPropagation();
                onTogglePin(room.id);
              }}
              className={cn(
                "h-6 w-6 rounded-md text-muted-foreground",
                "hover:bg-background/85 hover:text-foreground",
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
          <TooltipContent side="top" className="text-xs">
            {pinLabel}
          </TooltipContent>
        </Tooltip>

        {onToggleArchive && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                data-room-action="archive"
                aria-label={archiveLabel}
                disabled={!canEdit || busy}
                onClick={(event) => {
                  event.stopPropagation();
                  onToggleArchive(room.id, !room.archived);
                }}
                className="h-6 w-6 rounded-md text-muted-foreground hover:bg-background/85 hover:text-foreground"
              >
                {room.archived ? (
                  <ArchiveRestore className="h-3.5 w-3.5" aria-hidden="true" />
                ) : (
                  <Archive className="h-3.5 w-3.5" aria-hidden="true" />
                )}
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">
              {archiveLabel}
            </TooltipContent>
          </Tooltip>
        )}

        {onRequestDelete && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                data-room-action="delete"
                aria-label={labels.deleteRoom}
                disabled={!canEdit || busy}
                onClick={(event) => {
                  event.stopPropagation();
                  onRequestDelete(room);
                }}
                className="h-6 w-6 rounded-md text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
              >
                <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent side="top" className="text-xs">
              {labels.deleteRoom}
            </TooltipContent>
          </Tooltip>
        )}
      </div>
    </div>
  );
});
