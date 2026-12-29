import React, { useMemo } from "react";
import { Archive, ArchiveRestore, Cloud, Plus, Search, Trash2, X } from "lucide-react";
import { formatDateTime } from "../../api";
import { getComposerMessages, type ComposerLocale } from "../../features/rooms/composer";
import { resolvePeerHarnessKind } from "../../harnesses";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { PeerAvatar } from "../PeerAvatar";
import { SelectDropdown } from "../Dropdown";
import { UiTooltip } from "../ui/Tooltip";
import type { LiveStreamState, PeerStatusSummary, Room } from "../../types";
import type { ChatRoom, RoomFilterMode, RoomSortMode } from "./types";
import { normalizeEpochMs, resolvePeerAvatarUrl } from "./utils";

export interface RoomSidebarProps {
  totalRoomsCount: number;
  visibleRooms: ChatRoom[];
  archivedCount: number;
  selectedRoomId: string;
  filterMode: RoomFilterMode;
  sortMode: RoomSortMode;
  roomQuery: string;
  onFilterModeChange: (mode: RoomFilterMode) => void;
  onSortModeChange: (mode: RoomSortMode) => void;
  onRoomQueryChange: (value: string) => void;
  onSelectRoom: (roomId: string) => void;
  onOpenNewRoom?: () => void;
  onToggleArchive: (room: Room) => void;
  onRequestDelete: (room: Room) => void;
  busyRooms: ReadonlySet<string>;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  liveStreams: Record<string, LiveStreamState>;
  unreadCounts: ReadonlyMap<string, number>;
  chatLocale: ComposerLocale;
}

export const RoomSidebar: React.FC<RoomSidebarProps> = ({
  totalRoomsCount,
  visibleRooms,
  archivedCount,
  selectedRoomId,
  filterMode,
  sortMode,
  roomQuery,
  onFilterModeChange,
  onSortModeChange,
  onRoomQueryChange,
  onSelectRoom,
  onOpenNewRoom,
  onToggleArchive,
  onRequestDelete,
  busyRooms,
  peers,
  peerAvatars,
  liveStreams,
  unreadCounts,
  chatLocale,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const chat = getComposerMessages(chatLocale);

  const streamingRoomIds = useMemo(() => {
    const ids = new Set<string>();
    for (const s of Object.values(liveStreams)) {
      if (s.text.length > 0 || s.steps.length > 0) ids.add(s.room_id);
    }
    return ids;
  }, [liveStreams]);

  const peerMap = useMemo(() => new Map(peers.map((p) => [p.id, p])), [peers]);
  const timeFormatter = useMemo(() => new Intl.DateTimeFormat(resolvedLocale, {
    hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  }), [resolvedLocale]);
  const activeCount = totalRoomsCount - archivedCount;

  return (
    <aside className="list-pane rooms-sidebar" aria-label={t.app.tabs.rooms.title}>
      <div className="pane-header rooms-sidebar-head">
        <span className="rooms-sidebar-title">
          {fmt(t.rooms.roomsHeading, { count: visibleRooms.length })}
        </span>
        {onOpenNewRoom && (
          <button
            type="button"
            className="btn btn-sm btn-primary rooms-new-btn"
            title={chat.newRoom}
            onClick={onOpenNewRoom}
          >
            <Plus size={13} aria-hidden="true" />
            <span>{chatLocale === "zh" ? "新建聊天" : "New Chat"}</span>
          </button>
        )}
      </div>

      <div className="rooms-sidebar-controls">
        <div className="rooms-filter-row">
          <div className="rooms-filter-input-wrap">
            <Search size={13} className="rooms-filter-icon" aria-hidden="true" />
            <input
              type="search"
              className="rooms-filter-input"
              placeholder={t.rooms.filterRoomsPlaceholder}
              aria-label={t.rooms.filterRoomsPlaceholder}
              value={roomQuery}
              onChange={(e) => onRoomQueryChange(e.target.value)}
            />
            {roomQuery && (
              <button
                type="button"
                className="rooms-filter-clear"
                aria-label={t.rooms.clearRoomFilter}
                onClick={() => onRoomQueryChange("")}
              >
                <X size={12} />
              </button>
            )}
          </div>

          <SelectDropdown
            size="sm"
            ariaLabel={t.rooms.sortRoomsLabel}
            value={sortMode}
            onChange={(val) => onSortModeChange(val as RoomSortMode)}
            options={[
              { value: "recent", label: t.rooms.sortRecent },
              { value: "title", label: t.rooms.sortTitle },
              { value: "members", label: t.rooms.sortMembers },
            ]}
            minWidth={84}
          />
        </div>

        <div className="rooms-sidebar-meta-bar">
          <div className="rooms-segmented" role="tablist" aria-label={t.app.tabs.rooms.title}>
            {(
              [
                { id: "active", label: t.rooms.filterActive, count: activeCount },
                { id: "all", label: t.rooms.filterAll, count: totalRoomsCount },
                { id: "archived", label: t.rooms.filterArchived, count: archivedCount },
              ] as const
            ).map((item) => (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={filterMode === item.id}
                className={`rooms-seg-btn ${filterMode === item.id ? "is-active" : ""}`}
                onClick={() => onFilterModeChange(item.id)}
              >
                <span>{item.label}</span>
                {item.count > 0 && <span className="rooms-seg-count">{item.count}</span>}
              </button>
            ))}
          </div>
        </div>
      </div>

      <div className="scroll-list rooms-list">
        {totalRoomsCount === 0 ? (
          <div className="rooms-sidebar-empty">{t.rooms.emptyTitle}</div>
        ) : visibleRooms.length === 0 ? (
          <div className="rooms-sidebar-empty">
            {roomQuery.trim()
              ? fmt(t.rooms.roomSearchNoMatches, { query: roomQuery.trim() })
              : filterMode === "active" && archivedCount > 0
                ? t.rooms.noActiveRooms
                : t.rooms.emptyFilteredRooms}
          </div>
        ) : (
          visibleRooms.map((room) => {
            const members = room.members ?? [];
            const isSelected = selectedRoomId === room.id;
            const isStreaming = streamingRoomIds.has(room.id);
            const unread = isSelected ? 0 : unreadCounts.get(room.id) ?? 0;
            const hasOnlinePeer = members.some((id) => peerMap.get(id)?.online);
            const hasBusyPeer = members.some((id) => peerMap.get(id)?.busy);
            const status = isStreaming ? "streaming" : hasBusyPeer ? "busy" : hasOnlinePeer ? "online" : "offline";
            const cloudCount = room.cloud_opt_in_peers?.length ?? 0;
            const shortId = room.id.replace(/^room-/, "").slice(0, 8);
            const title = room.title || fmt(t.rooms.roomFallbackTitle, { id: shortId });
            const updated = new Date(normalizeEpochMs(room.updated_at));
            const memberNames = members.map((id) => peerMap.get(id)?.display_name?.trim() || id).join(", ");
            const visibleMembers = members.slice(0, 3);
            const extraMembers = Math.max(0, members.length - visibleMembers.length);

            return (
              <div key={room.id} className="room-list-item">
                <button
                  type="button"
                  aria-current={isSelected || undefined}
                  className={`list-row rooms-row ${isSelected ? "active" : ""} ${room.archived ? "is-archived" : ""}`}
                  onClick={() => onSelectRoom(room.id)}
                >
                  <span className="list-row-top rooms-row-top">
                    <span className="rooms-row-title-wrap">
                      <span className={`rooms-status-dot is-${status}`} aria-hidden="true" />
                      <span className="list-row-title" title={title}>{title}</span>
                    </span>
                    <span className="rooms-row-badges">
                      <span className="rooms-row-time" title={formatDateTime(room.updated_at, resolvedLocale)}>
                        {updated.getTime() > 0 ? timeFormatter.format(updated) : "—"}
                      </span>
                      {unread > 0 && (
                        <span
                          className="rooms-unread-pill"
                          aria-label={fmt(t.rooms.unreadBadge, { count: unread })}
                        >
                          {unread > 99 ? "99+" : unread}
                        </span>
                      )}
                      {isStreaming && (
                        <span className="rooms-live-chip" aria-label={t.rooms.streaming}>
                          LIVE
                        </span>
                      )}
                    </span>
                  </span>

                  <span className="rooms-row-mid">
                    {visibleMembers.length > 0 && (
                      <span className="rooms-avatar-stack" aria-hidden="true">
                        {visibleMembers.map((peerId) => {
                          const kind = resolvePeerHarnessKind(peerId, peers);
                          return (
                            <span key={peerId} className="rooms-avatar-stack-item">
                              <PeerAvatar
                                peerId={peerId}
                                harnessKind={kind}
                                avatarUrl={resolvePeerAvatarUrl(peerId, peerAvatars, kind)}
                                size={18}
                              />
                            </span>
                          );
                        })}
                        {extraMembers > 0 && (
                          <span className="rooms-avatar-overflow">+{extraMembers}</span>
                        )}
                      </span>
                    )}
                    <span className="rooms-row-members" title={memberNames || room.id}>
                      {memberNames || shortId}
                    </span>

                    <span className="rooms-row-meta-tags">
                      {cloudCount > 0 && (
                        <span className="pill amber" title={fmt(t.rooms.cloudOptInBadge, { count: cloudCount })}>
                          <Cloud size={11} aria-hidden="true" />
                          {cloudCount}
                        </span>
                      )}
                      {room.archived && <span className="pill slate">{t.rooms.archivedBadge}</span>}
                    </span>
                  </span>
                </button>

                <div className="room-row-actions">
                  <UiTooltip
                    content={room.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                    side="top"
                  >
                    <button
                      type="button"
                      className="room-row-action-btn"
                      aria-label={room.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                      disabled={busyRooms.has(room.id)}
                      onClick={(e) => {
                        e.stopPropagation();
                        onToggleArchive(room);
                      }}
                    >
                      {room.archived ? <ArchiveRestore size={12} /> : <Archive size={12} />}
                    </button>
                  </UiTooltip>
                  <UiTooltip content={t.rooms.deleteRoom} side="top">
                    <button
                      type="button"
                      className="room-row-action-btn danger"
                      aria-label={t.rooms.deleteRoom}
                      disabled={busyRooms.has(room.id)}
                      onClick={(e) => {
                        e.stopPropagation();
                        onRequestDelete(room);
                      }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </UiTooltip>
                </div>
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
};
