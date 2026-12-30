import {
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Button, Chip, SearchField } from "@heroui/react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  Archive,
  ChevronRight,
  Folder,
  FolderOpen,
  Layers,
  MessageSquarePlus,
  Pin,
  Settings,
} from "lucide-react";
import { cn } from "@/lib/utils";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Separator } from "@/components/ui/separator";
import type {
  ApprovalBlockedPayload,
  DeliveryRecord,
  PeerStatusSummary,
  Room,
  SessionRef,
} from "@/types";
import { getSidebarMessages } from "./messages";
import {
  ARCHIVED_GROUP_KEY,
  COLLAPSED_GROUPS_STORAGE_KEY,
  PINNED_GROUP_KEY,
  PINNED_STORAGE_KEY,
  deriveRoomStatusIndex,
  extractWorkspaceKey,
  groupRoomsByWorkspace,
  loadStringSetFromStorage,
  saveStringSetToStorage,
  type RoomApprovalLike,
} from "./model";
import { RoomRow } from "./RoomRow";

export interface RoomsSidebarProps {
  rooms: readonly Room[];
  selectedRoomId: string;
  peers: readonly PeerStatusSummary[];
  sessions?: readonly SessionRef[];
  deliveries?: readonly DeliveryRecord[];
  pendingApprovals?: readonly RoomApprovalLike[];
  approvalAlerts?: readonly ApprovalBlockedPayload[];
  activeStreamRoomIds?: ReadonlySet<string> | readonly string[];
  peerAvatars?: Readonly<Record<string, string>>;
  locale?: string;
  canCreate?: boolean;
  loading?: boolean;
  error?: string | null;
  refreshing?: boolean;
  onRetry?: () => void;
  highlightedRoomId?: string | null;
  onSelectRoom: (roomId: string) => void;
  onCreateRoom?: () => void;
  onCreateRoomInWorkspace?: (cwd: string) => void;
  onArchiveRoom?: (roomId: string, archived: boolean) => Promise<void> | void;
  onDeleteRoom?: (roomId: string) => Promise<void> | void;
  onOpenSettings?: () => void;
  className?: string;
}

type SidebarListItem =
  | {
      kind: "group-header";
      key: string;
      groupKey: string;
      variant: "pinned" | "workspace" | "archived";
      label: string;
      cwd: string;
      count: number;
      expanded: boolean;
      isGeneral?: boolean;
      spaced?: boolean;
    }
  | {
      kind: "room";
      key: string;
      room: Room;
      groupKey: string;
      indented: boolean;
    }
  | {
      kind: "divider";
      key: string;
    }
  | {
      kind: "empty";
      key: string;
      message: string;
    };

const ESTIMATED_HEADER_HEIGHT = 34;
const ESTIMATED_SPACED_HEADER_HEIGHT = 40;
const ESTIMATED_ROOM_HEIGHT = 62;
const ESTIMATED_DIVIDER_HEIGHT = 17;
const ESTIMATED_EMPTY_HEIGHT = 84;
const SIDEBAR_INITIAL_RECT = { width: 264, height: 600 };

export function RoomsSidebar({
  rooms,
  selectedRoomId,
  peers,
  sessions,
  deliveries,
  pendingApprovals,
  approvalAlerts,
  activeStreamRoomIds,
  peerAvatars,
  locale = "zh-CN",
  canCreate = true,
  loading = false,
  error = null,
  refreshing = false,
  onRetry,
  highlightedRoomId = null,
  onSelectRoom,
  onCreateRoom,
  onCreateRoomInWorkspace,
  onArchiveRoom,
  onDeleteRoom,
  onOpenSettings,
  className,
}: RoomsSidebarProps) {
  const labels = getSidebarMessages(locale);
  const [rawQuery, setRawQuery] = useState("");
  const [pendingDeleteRoom, setPendingDeleteRoom] = useState<Room | null>(null);
  const [busyRoomId, setBusyRoomId] = useState<string | null>(null);
  const deferredQuery = useDeferredValue(rawQuery);
  const isSearching = deferredQuery.trim().length > 0;

  const [pinnedIds, setPinnedIds] = useState<Set<string>>(() =>
    loadStringSetFromStorage(PINNED_STORAGE_KEY),
  );
  const [collapsedKeys, setCollapsedKeys] = useState<Set<string>>(() => {
    const stored = loadStringSetFromStorage(COLLAPSED_GROUPS_STORAGE_KEY);
    // Archived group is collapsed by default on first visit.
    if (!stored.has(ARCHIVED_GROUP_KEY) && typeof localStorage !== "undefined") {
      try {
        if (!localStorage.getItem(COLLAPSED_GROUPS_STORAGE_KEY)) {
          stored.add(ARCHIVED_GROUP_KEY);
        }
      } catch {
        stored.add(ARCHIVED_GROUP_KEY);
      }
    }
    return stored;
  });

  const scrollViewportRef = useRef<HTMLDivElement | null>(null);
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const lastAutoExpandedRoomRef = useRef<string>("");
  const pendingScrollRoomIdRef = useRef<string | null>(null);

  const peerLookup = useMemo(() => {
    const map = new Map<string, PeerStatusSummary>();
    for (const peer of peers) map.set(peer.id, peer);
    return map;
  }, [peers]);

  const statusIndex = useMemo(
    () =>
      deriveRoomStatusIndex({
        rooms,
        pendingApprovals,
        approvalAlerts,
        deliveries,
        sessions,
        activeStreamRoomIds,
      }),
    [
      rooms,
      pendingApprovals,
      approvalAlerts,
      deliveries,
      sessions,
      activeStreamRoomIds,
    ],
  );

  const grouped = useMemo(
    () =>
      groupRoomsByWorkspace({
        rooms,
        pinnedRoomIds: pinnedIds,
        query: deferredQuery,
        generalLabel: labels.generalWorkspace,
        peerLookup,
      }),
    [rooms, pinnedIds, deferredQuery, labels.generalWorkspace, peerLookup],
  );

  const togglePin = useCallback((roomId: string) => {
    setPinnedIds((prev) => {
      const next = new Set(prev);
      if (next.has(roomId)) next.delete(roomId);
      else next.add(roomId);
      saveStringSetToStorage(PINNED_STORAGE_KEY, next);
      return next;
    });
  }, []);

  const setGroupOpen = useCallback((key: string, open: boolean) => {
    setCollapsedKeys((prev) => {
      const next = new Set(prev);
      if (open) next.delete(key);
      else next.add(key);
      saveStringSetToStorage(COLLAPSED_GROUPS_STORAGE_KEY, next);
      return next;
    });
  }, []);

  const isGroupExpanded = useCallback(
    (key: string): boolean => {
      // Expand matching groups automatically while filtering.
      if (isSearching) return true;
      return !collapsedKeys.has(key);
    },
    [isSearching, collapsedKeys],
  );

  const { flatItems, roomIndexById } = useMemo(() => {
    const items: SidebarListItem[] = [];
    const indexById = new Map<string, number>();

    const pushRoom = (room: Room, groupKey: string, indented: boolean) => {
      indexById.set(room.id, items.length);
      items.push({
        kind: "room",
        key: `room:${groupKey}:${room.id}`,
        room,
        groupKey,
        indented,
      });
    };

    if (grouped.pinnedRooms.length > 0) {
      const expanded = isGroupExpanded(PINNED_GROUP_KEY);
      items.push({
        kind: "group-header",
        key: `hdr:${PINNED_GROUP_KEY}`,
        groupKey: PINNED_GROUP_KEY,
        variant: "pinned",
        label: labels.pinnedGroup,
        cwd: "",
        count: grouped.pinnedRooms.length,
        expanded,
      });
      if (expanded) {
        for (const room of grouped.pinnedRooms) {
          pushRoom(room, PINNED_GROUP_KEY, false);
        }
      }
    }

    for (const group of grouped.workspaceGroups) {
      const expanded = isGroupExpanded(group.key);
      items.push({
        kind: "group-header",
        key: `hdr:ws:${group.key || "__general__"}`,
        groupKey: group.key,
        variant: "workspace",
        label: group.label,
        cwd: group.cwd,
        count: group.rooms.length,
        expanded,
        isGeneral: group.isGeneral,
        spaced: items.length > 0,
      });
      if (expanded) {
        for (const room of group.rooms) {
          pushRoom(room, group.key, true);
        }
      }
    }

    if (!loading && grouped.totalMatchedCount === 0) {
      items.push({
        kind: "empty",
        key: isSearching ? "empty:search" : "empty:active",
        message: isSearching ? labels.emptySearch : labels.emptyActive,
      });
    }

    if (grouped.archivedRooms.length > 0) {
      if (items.length > 0) {
        items.push({ kind: "divider", key: "divider:archived" });
      }
      const expanded = isGroupExpanded(ARCHIVED_GROUP_KEY);
      items.push({
        kind: "group-header",
        key: `hdr:${ARCHIVED_GROUP_KEY}`,
        groupKey: ARCHIVED_GROUP_KEY,
        variant: "archived",
        label: labels.archivedGroup,
        cwd: "",
        count: grouped.archivedRooms.length,
        expanded,
      });
      if (expanded) {
        for (const room of grouped.archivedRooms) {
          pushRoom(room, ARCHIVED_GROUP_KEY, true);
        }
      }
    }

    return { flatItems: items, roomIndexById: indexById };
  }, [
    grouped,
    isGroupExpanded,
    isSearching,
    loading,
    labels.archivedGroup,
    labels.emptyActive,
    labels.emptySearch,
    labels.pinnedGroup,
  ]);

  const virtualizer = useVirtualizer({
    count: flatItems.length,
    getScrollElement: () => scrollViewportRef.current,
    getItemKey: (index) => flatItems[index]?.key ?? index,
    estimateSize: (index) => {
      const item = flatItems[index];
      if (!item) return ESTIMATED_ROOM_HEIGHT;
      switch (item.kind) {
        case "group-header":
          return item.spaced ? ESTIMATED_SPACED_HEADER_HEIGHT : ESTIMATED_HEADER_HEIGHT;
        case "room":
          return ESTIMATED_ROOM_HEIGHT;
        case "divider":
          return ESTIMATED_DIVIDER_HEIGHT;
        case "empty":
          return ESTIMATED_EMPTY_HEIGHT;
      }
    },
    overscan: 8,
    initialRect: SIDEBAR_INITIAL_RECT,
  });

  // Auto-expand the target group & scroll into view via virtualizer whenever a room is selected/created.
  useEffect(() => {
    const targetId = highlightedRoomId || selectedRoomId;
    if (!targetId) return;

    if (targetId !== lastAutoExpandedRoomRef.current) {
      const targetRoom = rooms.find((room) => room.id === targetId);
      if (!targetRoom) return;
      lastAutoExpandedRoomRef.current = targetId;
      pendingScrollRoomIdRef.current = targetId;

      if (!isSearching) {
        const groupKey = targetRoom.archived
          ? ARCHIVED_GROUP_KEY
          : pinnedIds.has(targetRoom.id)
            ? PINNED_GROUP_KEY
            : extractWorkspaceKey(targetRoom);

        if (collapsedKeys.has(groupKey)) {
          setCollapsedKeys((prev) => {
            if (!prev.has(groupKey)) return prev;
            const next = new Set(prev);
            next.delete(groupKey);
            saveStringSetToStorage(COLLAPSED_GROUPS_STORAGE_KEY, next);
            return next;
          });
          return;
        }
      }
    }

    const pendingId = pendingScrollRoomIdRef.current;
    if (!pendingId) return;
    const targetIndex = roomIndexById.get(pendingId);
    if (targetIndex === undefined) return;

    const raf = requestAnimationFrame(() => {
      pendingScrollRoomIdRef.current = null;
      virtualizer.scrollToIndex(targetIndex, { align: "auto" });
    });
    return () => cancelAnimationFrame(raf);
  }, [
    highlightedRoomId,
    selectedRoomId,
    rooms,
    pinnedIds,
    collapsedKeys,
    isSearching,
    roomIndexById,
    virtualizer,
  ]);

  const handleToggleArchive = useCallback(
    (roomId: string, archived: boolean) => {
      if (!onArchiveRoom || busyRoomId === roomId) return;
      setBusyRoomId(roomId);
      void Promise.resolve(onArchiveRoom(roomId, archived))
        .catch(() => {
          // Parent surfaces toast/errors.
        })
        .finally(() => {
          setBusyRoomId((cur) => (cur === roomId ? null : cur));
        });
    },
    [onArchiveRoom, busyRoomId],
  );

  const handleConfirmDelete = useCallback(async () => {
    const target = pendingDeleteRoom;
    if (!target || !onDeleteRoom || busyRoomId === target.id) return;
    setBusyRoomId(target.id);
    try {
      await onDeleteRoom(target.id);
      setPendingDeleteRoom(null);
    } catch {
      setPendingDeleteRoom(null);
    } finally {
      setBusyRoomId((cur) => (cur === target.id ? null : cur));
    }
  }, [pendingDeleteRoom, onDeleteRoom, busyRoomId]);

  const handleCreateInWorkspace = useCallback(
    (cwd: string) => {
      if (onCreateRoomInWorkspace) {
        onCreateRoomInWorkspace(cwd);
      } else if (onCreateRoom) {
        onCreateRoom();
      }
    },
    [onCreateRoomInWorkspace, onCreateRoom],
  );

  const virtualItems = virtualizer.getVirtualItems();

  return (
    <aside
      aria-label={labels.sidebarAriaLabel}
      data-rooms-sidebar=""
      className={cn(
        "flex h-full w-[264px] shrink-0 flex-col bg-sidebar text-foreground",
        "border-r border-border/70 select-none",
        className,
      )}
    >
      {/* Top action & search header */}
      <div className="flex flex-col gap-2.5 px-3 pt-3.5 pb-2.5">
        {(onCreateRoom || onCreateRoomInWorkspace) && (
          <div className="w-full" title={canCreate ? undefined : labels.offlineTooltip}>
            <Button
              type="button"
              variant="secondary"
              size="sm"
              fullWidth
              isDisabled={!canCreate}
              onPress={() => (onCreateRoom ? onCreateRoom() : onCreateRoomInWorkspace?.(""))}
              className={cn(
                "h-9 w-full justify-center gap-2 rounded-xl px-3 text-[13px] font-medium",
                "bg-card text-foreground shadow-[var(--surface-shadow)] hover:bg-[var(--surface-hover)]",
              )}
            >
              <MessageSquarePlus className="h-4 w-4 shrink-0 text-primary" aria-hidden="true" />
              <span className="truncate">{labels.newRoom}</span>
            </Button>
          </div>
        )}

        <SearchField
          value={rawQuery}
          onChange={setRawQuery}
          variant="secondary"
          fullWidth
          aria-label={labels.searchPlaceholder}
        >
          <SearchField.Group className="h-9 rounded-xl border border-transparent bg-[var(--default-soft)] shadow-none transition-colors focus-within:border-primary/35 focus-within:bg-card focus-within:shadow-[var(--field-shadow)]">
            <SearchField.SearchIcon className="h-3.5 w-3.5 text-muted-foreground" />
            <SearchField.Input
              placeholder={labels.searchPlaceholder}
              className="text-xs placeholder:text-muted-foreground/80"
            />
            <SearchField.ClearButton
              aria-label={labels.searchClear}
              className="h-5 w-5 text-muted-foreground hover:text-foreground"
            />
          </SearchField.Group>
        </SearchField>
      </div>

      {/* Virtualized native overflow container (zero Radix ScrollArea flicker, zero content-visibility: auto) */}
      <div
        ref={scrollViewportRef}
        data-sidebar-scroll=""
        className="min-h-0 flex-1 overflow-y-auto"
      >
        <div className="w-full min-w-0 px-2.5 pb-3">
          {error && (
            <div
              role="alert"
              className="mx-1 mb-1 flex flex-col gap-1.5 rounded-lg bg-destructive/10 px-2.5 py-2 text-xs text-destructive"
            >
              <span className="break-words">{error}</span>
              {rooms.length > 0 && (
                <span className="text-[11px] text-muted-foreground">
                  {labels.staleResults}
                </span>
              )}
              {onRetry && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  isDisabled={refreshing}
                  onPress={onRetry}
                  className="h-6 w-fit rounded-md px-2 text-xs"
                >
                  {labels.retry}
                </Button>
              )}
            </div>
          )}

          {loading && rooms.length === 0 && (
            <p role="status" className="px-2.5 py-4 text-center text-xs text-muted-foreground">
              {labels.loading}
            </p>
          )}

          <div
            ref={scrollContainerRef}
            aria-label={labels.roomsListAriaLabel}
            className="relative w-full min-w-0"
            style={{ height: `${virtualizer.getTotalSize()}px` }}
          >
            {virtualItems.map((virtualItem) => {
              const item = flatItems[virtualItem.index];
              if (!item) return null;

              const style = {
                position: "absolute" as const,
                top: 0,
                left: 0,
                width: "100%",
                transform: `translateY(${virtualItem.start}px)`,
              };

              if (item.kind === "divider") {
                return (
                  <div
                    key={item.key}
                    data-index={virtualItem.index}
                    ref={virtualizer.measureElement}
                    style={style}
                    className="py-2"
                  >
                    <Separator className="opacity-60" />
                  </div>
                );
              }

              if (item.kind === "empty") {
                return (
                  <div
                    key={item.key}
                    data-index={virtualItem.index}
                    ref={virtualizer.measureElement}
                    style={style}
                    className="px-3 py-8 text-center text-xs text-muted-foreground"
                  >
                    {item.message}
                  </div>
                );
              }

              if (item.kind === "group-header") {
                const toggleLabel = (
                  item.expanded ? labels.collapseGroup : labels.expandGroup
                ).replace("{name}", item.label);

                if (item.variant === "pinned") {
                  return (
                    <div
                      key={item.key}
                      data-index={virtualItem.index}
                      ref={virtualizer.measureElement}
                      style={style}
                      data-workspace-group="pinned"
                      className="flex items-center px-1.5 py-1"
                    >
                      <button
                        type="button"
                        aria-expanded={item.expanded}
                        aria-label={toggleLabel}
                        onClick={() => setGroupOpen(item.groupKey, !item.expanded)}
                        className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] font-semibold uppercase tracking-[0.04em] text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50"
                      >
                        <ChevronRight
                          className={cn(
                            "h-3 w-3 shrink-0 transition-transform duration-150",
                            item.expanded && "rotate-90",
                          )}
                          aria-hidden="true"
                        />
                        <Pin className="h-3 w-3 shrink-0 text-primary/80" aria-hidden="true" />
                        <span className="truncate">{item.label}</span>
                        <Chip
                          size="sm"
                          variant="soft"
                          color="default"
                          className="ml-auto h-4 min-w-[18px] justify-center px-1.5 py-0 text-[10px] font-medium leading-none tabular-nums"
                        >
                          <Chip.Label className="px-0">{item.count}</Chip.Label>
                        </Chip>
                      </button>
                    </div>
                  );
                }

                if (item.variant === "archived") {
                  return (
                    <div
                      key={item.key}
                      data-index={virtualItem.index}
                      ref={virtualizer.measureElement}
                      style={style}
                      data-workspace-group="archived"
                      className="flex items-center px-1.5 py-1"
                    >
                      <button
                        type="button"
                        aria-expanded={item.expanded}
                        aria-label={toggleLabel}
                        onClick={() => setGroupOpen(item.groupKey, !item.expanded)}
                        className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] font-medium text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50"
                      >
                        <ChevronRight
                          className={cn(
                            "h-3 w-3 shrink-0 transition-transform duration-150",
                            item.expanded && "rotate-90",
                          )}
                          aria-hidden="true"
                        />
                        <Archive className="h-3 w-3 shrink-0" aria-hidden="true" />
                        <span className="truncate">{item.label}</span>
                        <Chip
                          size="sm"
                          variant="soft"
                          color="default"
                          className="ml-auto h-4 min-w-[18px] justify-center px-1.5 py-0 text-[10px] font-medium leading-none tabular-nums"
                        >
                          <Chip.Label className="px-0">{item.count}</Chip.Label>
                        </Chip>
                      </button>
                    </div>
                  );
                }

                const createLabel = labels.newRoomInWorkspace.replace("{name}", item.label);
                const GroupIcon = item.isGeneral
                  ? Layers
                  : item.expanded
                    ? FolderOpen
                    : Folder;

                return (
                  <div
                    key={item.key}
                    data-index={virtualItem.index}
                    ref={virtualizer.measureElement}
                    style={style}
                    data-workspace-group={item.groupKey || "general"}
                    className={cn("group/ws relative flex items-center px-1.5 pb-1", item.spaced ? "pt-2" : "pt-1")}
                  >
                    <button
                      type="button"
                      title={item.cwd || item.label}
                      aria-expanded={item.expanded}
                      aria-label={toggleLabel}
                      onClick={() => setGroupOpen(item.groupKey, !item.expanded)}
                      className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[12px] font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50"
                    >
                      <ChevronRight
                        className={cn(
                          "h-3 w-3 shrink-0 transition-transform duration-150",
                          item.expanded && "rotate-90",
                        )}
                        aria-hidden="true"
                      />
                      <GroupIcon
                        className={cn(
                          "h-3.5 w-3.5 shrink-0",
                          item.isGeneral ? "text-muted-foreground/80" : "text-primary/75",
                        )}
                        aria-hidden="true"
                      />
                      <span className="truncate">{item.label}</span>
                      <Chip
                        size="sm"
                        variant="soft"
                        color="default"
                        className="ml-auto h-4 min-w-[18px] justify-center px-1.5 py-0 text-[10px] font-medium leading-none tabular-nums text-muted-foreground transition-opacity duration-100 group-hover/ws:opacity-0 group-focus-within/ws:opacity-0"
                      >
                        <Chip.Label className="px-0">{item.count}</Chip.Label>
                      </Chip>
                    </button>

                    {(onCreateRoomInWorkspace || onCreateRoom) && (
                      <button
                        type="button"
                        disabled={!canCreate}
                        title={createLabel}
                        aria-label={createLabel}
                        onClick={(event) => {
                          event.stopPropagation();
                          handleCreateInWorkspace(item.cwd);
                        }}
                        className={cn(
                          "absolute right-1.5 top-1/2 inline-flex h-5 w-5 -translate-y-1/2 shrink-0 items-center justify-center rounded-md text-muted-foreground",
                          "opacity-0 transition-opacity duration-100 hover:bg-primary/10 hover:text-primary",
                          "focus-visible:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50",
                          "disabled:pointer-events-none disabled:opacity-40 group-hover/ws:opacity-100",
                        )}
                      >
                        <MessageSquarePlus className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                    )}
                  </div>
                );
              }

              const { room, indented } = item;
              const status = statusIndex.get(room.id);
              return (
                <div
                  key={item.key}
                  data-index={virtualItem.index}
                  ref={virtualizer.measureElement}
                  style={style}
                  className={cn("pb-1", indented && "pl-1")}
                >
                  <RoomRow
                    room={room}
                    active={room.id === selectedRoomId}
                    pinned={pinnedIds.has(room.id)}
                    highlighted={room.id === highlightedRoomId}
                    canEdit={canCreate}
                    busy={busyRoomId === room.id}
                    statusTone={status?.tone ?? "idle"}
                    locale={locale}
                    labels={labels}
                    peerLookup={peerLookup}
                    peerAvatars={peerAvatars}
                    onSelect={onSelectRoom}
                    onTogglePin={togglePin}
                    onToggleArchive={onArchiveRoom ? handleToggleArchive : undefined}
                    onRequestDelete={onDeleteRoom ? setPendingDeleteRoom : undefined}
                  />
                </div>
              );
            })}
          </div>
        </div>
      </div>

      {/* Bottom-pinned Settings gear entry */}
      {onOpenSettings && (
        <div className="border-t border-border/70 p-2.5" title={labels.settingsTitle}>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            fullWidth
            aria-label={labels.settingsTitle}
            data-open-settings=""
            onPress={onOpenSettings}
            className="h-9 w-full justify-start gap-2 rounded-xl px-2.5 text-xs font-medium text-muted-foreground hover:bg-[var(--default-hover)] hover:text-foreground"
          >
            <Settings className="h-4 w-4 shrink-0" aria-hidden="true" />
            <span className="truncate">{labels.settings}</span>
          </Button>
        </div>
      )}

      {/* Delete confirmation dialog */}
      <AlertDialog
        open={pendingDeleteRoom !== null}
        onOpenChange={(open) => {
          if (!open && busyRoomId !== pendingDeleteRoom?.id) {
            setPendingDeleteRoom(null);
          }
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{labels.deleteRoomTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {labels.deleteRoomConfirm.replace(
                "{title}",
                pendingDeleteRoom?.title?.trim() ||
                  pendingDeleteRoom?.id ||
                  labels.untitledRoom,
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={Boolean(pendingDeleteRoom && busyRoomId === pendingDeleteRoom.id)}>
              {labels.cancel}
            </AlertDialogCancel>
            <AlertDialogAction
              disabled={Boolean(pendingDeleteRoom && busyRoomId === pendingDeleteRoom.id)}
              onClick={(event) => {
                event.preventDefault();
                void handleConfirmDelete();
              }}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              {labels.deleteRoom}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </aside>
  );
}
