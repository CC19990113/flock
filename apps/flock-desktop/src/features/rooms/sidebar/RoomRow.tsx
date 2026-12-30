import { memo } from "react";
import { Archive, ArchiveRestore, Pin, PinOff, Trash2 } from "lucide-react";
import { cn } from "@/lib/utils";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import type { PeerStatusSummary, Room } from "@/types";
import {
  formatCompactTime,
  getRoomAgentSummary,
  type RoomStatusTone,
} from "./model";
import type { SidebarMessages } from "./messages";
import { RoomStatusDot, getStatusLabel } from "./RoomStatusDot";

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

const ROW_ACTION_BUTTON_CLASS =
  "inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg text-muted-foreground transition-colors duration-100 hover:bg-[var(--default-hover)] hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50 disabled:pointer-events-none disabled:opacity-45";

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
  const fullTimestamp =
    Number.isFinite(room.updated_at) && room.updated_at > 0
      ? new Date(room.updated_at).toLocaleString(locale)
      : undefined;
  const agents = getRoomAgentSummary(room, peerLookup, 5);
  const fullAgentLabel = agents.allIds
    .map((id) => peerLookup.get(id)?.display_name?.trim() || id)
    .join(", ");
  const pinLabel = pinned ? labels.unpinRoom : labels.pinRoom;
  const archiveLabel = room.archived ? labels.unarchiveRoom : labels.archiveRoom;
  const statusLabel = getStatusLabel(statusTone, labels);

  return (
    <div
      className={cn(
        "group relative flex w-full min-w-0 items-center rounded-xl transition-[background-color,box-shadow,color] duration-150",
        active
          ? "bg-card text-foreground shadow-[var(--surface-shadow)]"
          : "text-foreground/90 hover:bg-[var(--default)]/65",
        highlighted &&
          "ring-2 ring-primary/60 ring-offset-1 ring-offset-sidebar animate-[pulse_1.2s_ease-in-out_2]",
      )}
    >
      {active && (
        <span
          aria-hidden="true"
          className="pointer-events-none absolute left-1 top-1/2 h-4 w-[3px] -translate-y-1/2 rounded-full bg-primary"
        />
      )}
      <button
        type="button"
        data-room-id={room.id}
        data-room-row=""
        aria-current={active ? "page" : undefined}
        onClick={() => onSelect(room.id)}
        className={cn(
          "room-list-item flex w-full min-w-0 flex-col gap-1.5 rounded-xl px-3 py-2.5 text-left",
          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50",
        )}
      >
        {/* Row 1: 4-color status dot + bold truncated title + compact timestamp */}
        <div className="flex w-full min-w-0 items-center gap-2">
          <span className="inline-flex shrink-0" title={statusLabel}>
            <RoomStatusDot tone={statusTone} labels={labels} showTooltip={false} />
          </span>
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
              className="h-3 w-3 shrink-0 text-primary/75 transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0"
            />
          )}
          {compactTime && (
            <time
              dateTime={new Date(room.updated_at).toISOString()}
              title={fullTimestamp}
              className="shrink-0 text-[11px] leading-none tabular-nums text-muted-foreground transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0"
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
                    className={cn(
                      "inline-flex h-[18px] w-[18px] shrink-0 items-center justify-center overflow-hidden rounded-full bg-card ring-[1.5px]",
                      active ? "ring-card" : "ring-sidebar",
                    )}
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
                  className={cn(
                    "inline-flex h-[18px] min-w-[18px] shrink-0 items-center justify-center rounded-full bg-secondary px-1 text-[9px] font-semibold tabular-nums text-muted-foreground ring-[1.5px]",
                    active ? "ring-card" : "ring-sidebar",
                  )}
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

      {/* Soft left-edge fade behind hover capsule so truncated titles glide instead of hard-clipping */}
      <span
        aria-hidden="true"
        className="pointer-events-none absolute right-0 top-0 h-9 w-28 rounded-tr-xl opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-within:opacity-100"
        style={{
          background: active
            ? "linear-gradient(to left, var(--card) 66%, transparent 100%)"
            : "linear-gradient(to left, color-mix(in srgb, var(--default) 65%, var(--sidebar)) 66%, transparent 100%)",
        }}
      />

      {/* Zero-reflow GPU-only hover action capsule (Pin | Archive | Delete) — native title/aria-label, zero Radix Tooltip trees */}
      <div className="pointer-events-none absolute right-1.5 top-2 flex scale-95 items-center gap-0.5 rounded-xl bg-popover px-0.5 py-0.5 opacity-0 shadow-[var(--surface-shadow)] transition-[opacity,transform] duration-150 ease-[var(--m3-spring-spatial-fast)] group-hover:pointer-events-auto group-hover:scale-100 group-hover:opacity-100 group-focus-within:pointer-events-auto group-focus-within:scale-100 group-focus-within:opacity-100">
        <button
          type="button"
          data-room-action="pin"
          title={pinLabel}
          aria-label={pinLabel}
          aria-pressed={pinned}
          onClick={(event) => {
            event.stopPropagation();
            onTogglePin(room.id);
          }}
          className={cn(ROW_ACTION_BUTTON_CLASS, pinned && "text-primary")}
        >
          {pinned ? (
            <PinOff className="h-3.5 w-3.5" aria-hidden="true" />
          ) : (
            <Pin className="h-3.5 w-3.5" aria-hidden="true" />
          )}
        </button>

        {onToggleArchive && (
          <button
            type="button"
            data-room-action="archive"
            title={archiveLabel}
            aria-label={archiveLabel}
            disabled={!canEdit || busy}
            onClick={(event) => {
              event.stopPropagation();
              onToggleArchive(room.id, !room.archived);
            }}
            className={ROW_ACTION_BUTTON_CLASS}
          >
            {room.archived ? (
              <ArchiveRestore className="h-3.5 w-3.5" aria-hidden="true" />
            ) : (
              <Archive className="h-3.5 w-3.5" aria-hidden="true" />
            )}
          </button>
        )}

        {onRequestDelete && (
          <button
            type="button"
            data-room-action="delete"
            title={labels.deleteRoom}
            aria-label={labels.deleteRoom}
            disabled={!canEdit || busy}
            onClick={(event) => {
              event.stopPropagation();
              onRequestDelete(room);
            }}
            className={cn(
              ROW_ACTION_BUTTON_CLASS,
              "hover:bg-destructive/10 hover:text-destructive",
            )}
          >
            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
        )}
      </div>
    </div>
  );
});
