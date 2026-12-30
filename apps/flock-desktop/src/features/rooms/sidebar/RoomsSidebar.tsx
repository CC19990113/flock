import {
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  Archive,
  ChevronRight,
  Folder,
  FolderOpen,
  Layers,
  MessageSquarePlus,
  Pin,
  Search,
  Settings,
  X,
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
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  CollapsibleRoot as Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/Collapsible";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import { useSmoothWheelScroll } from "@/lib/useSmoothWheelScroll";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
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
  useSmoothWheelScroll(scrollViewportRef);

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

  // Auto-expand the target group & scroll into view whenever a room is selected/created.
  useEffect(() => {
    const targetId = highlightedRoomId || selectedRoomId;
    if (!targetId || targetId === lastAutoExpandedRoomRef.current) return;
    const targetRoom = rooms.find((room) => room.id === targetId);
    if (!targetRoom) return;
    lastAutoExpandedRoomRef.current = targetId;

    const groupKey = targetRoom.archived
      ? ARCHIVED_GROUP_KEY
      : pinnedIds.has(targetRoom.id)
        ? PINNED_GROUP_KEY
        : extractWorkspaceKey(targetRoom);

    setCollapsedKeys((prev) => {
      if (!prev.has(groupKey)) return prev;
      const next = new Set(prev);
      next.delete(groupKey);
      saveStringSetToStorage(COLLAPSED_GROUPS_STORAGE_KEY, next);
      return next;
    });

    const raf = requestAnimationFrame(() => {
      const container = scrollContainerRef.current;
      const row = container?.querySelector<HTMLElement>(
        `[data-room-id="${CSS.escape(targetId)}"]`,
      );
      row?.scrollIntoView?.({ block: "nearest", behavior: "smooth" });
    });
    return () => cancelAnimationFrame(raf);
  }, [highlightedRoomId, selectedRoomId, rooms, pinnedIds]);

  const isGroupExpanded = (key: string): boolean => {
    // Expand matching groups automatically while filtering.
    if (isSearching) return true;
    return !collapsedKeys.has(key);
  };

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

  const renderRow = (room: Room) => {
    const status = statusIndex.get(room.id);
    return (
      <RoomRow
        key={room.id}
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
    );
  };

  const handleCreateInWorkspace = (cwd: string) => {
    if (onCreateRoomInWorkspace) {
      onCreateRoomInWorkspace(cwd);
    } else if (onCreateRoom) {
      onCreateRoom();
    }
  };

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
      <div className="flex flex-col gap-2 px-3 pb-2 pt-3">
        {(onCreateRoom || onCreateRoomInWorkspace) && (
          <Button
            type="button"
            variant="secondary"
            size="sm"
            disabled={!canCreate}
            title={canCreate ? undefined : labels.offlineTooltip}
            onClick={() => (onCreateRoom ? onCreateRoom() : onCreateRoomInWorkspace?.(""))}
            className={cn(
              "h-8 w-full justify-center gap-2 rounded-lg font-medium",
              "bg-primary/[0.1] text-foreground hover:bg-primary/[0.16]",
              "border border-primary/15 shadow-none",
            )}
          >
            <MessageSquarePlus className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
            <span className="truncate">{labels.newRoom}</span>
          </Button>
        )}

        <div className="relative">
          <Search
            className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            type="search"
            value={rawQuery}
            onChange={(event) => setRawQuery(event.target.value)}
            placeholder={labels.searchPlaceholder}
            aria-label={labels.searchPlaceholder}
            className={cn(
              "h-8 rounded-lg border-transparent bg-muted/65 pl-8 pr-7 text-xs",
              "placeholder:text-muted-foreground/75 focus-visible:border-primary/40 focus-visible:bg-background",
            )}
          />
          {rawQuery && (
            <button
              type="button"
              aria-label={labels.searchClear}
              onClick={() => setRawQuery("")}
              className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-muted-foreground hover:text-foreground"
            >
              <X className="h-3 w-3" aria-hidden="true" />
            </button>
          )}
        </div>
      </div>

      {/* Scrollable workspace-grouped room list (native overflow container avoids Radix ScrollArea compositing flicker on macOS WKWebView) */}
      <div
        ref={scrollViewportRef}
        data-sidebar-scroll=""
        className="min-h-0 flex-1 overflow-y-auto"
      >
        <div
          ref={scrollContainerRef}
          aria-label={labels.roomsListAriaLabel}
          className="flex w-full min-w-0 flex-col gap-1 px-2 pb-3"
        >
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
                  disabled={refreshing}
                  onClick={onRetry}
                  className="h-6 w-fit px-2 text-xs"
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

          {/* Pinned conversations */}
          {grouped.pinnedRooms.length > 0 && (
            <Collapsible
              open={isGroupExpanded(PINNED_GROUP_KEY)}
              onOpenChange={(open) => setGroupOpen(PINNED_GROUP_KEY, open)}
              className="mb-1"
            >
              <div className="flex items-center px-1.5 py-1">
                <CollapsibleTrigger asChild>
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] font-semibold uppercase tracking-[0.04em] text-muted-foreground hover:text-foreground"
                  >
                    <ChevronRight
                      className={cn(
                        "h-3 w-3 shrink-0 transition-transform duration-150",
                        isGroupExpanded(PINNED_GROUP_KEY) && "rotate-90",
                      )}
                      aria-hidden="true"
                    />
                    <Pin className="h-3 w-3 shrink-0 text-primary/80" aria-hidden="true" />
                    <span className="truncate">{labels.pinnedGroup}</span>
                    <Badge
                      variant="secondary"
                      className="ml-auto h-4 min-w-[18px] justify-center rounded-full px-1.5 text-[10px] font-medium tabular-nums"
                    >
                      {grouped.pinnedRooms.length}
                    </Badge>
                  </button>
                </CollapsibleTrigger>
              </div>
              <CollapsibleContent className="flex flex-col gap-0.5">
                {grouped.pinnedRooms.map(renderRow)}
              </CollapsibleContent>
            </Collapsible>
          )}

          {/* Workspace directory groups */}
          {grouped.workspaceGroups.map((group) => {
            const expanded = isGroupExpanded(group.key);
            const createLabel = labels.newRoomInWorkspace.replace("{name}", group.label);
            const GroupIcon = group.isGeneral
              ? Layers
              : expanded
                ? FolderOpen
                : Folder;

            return (
              <Collapsible
                key={group.key || "__general__"}
                open={expanded}
                onOpenChange={(open) => setGroupOpen(group.key, open)}
                className="mb-1"
                data-workspace-group={group.key || "general"}
              >
                <div className="group/ws relative flex items-center px-1.5 py-1">
                  <CollapsibleTrigger asChild>
                    <button
                      type="button"
                      title={group.cwd || group.label}
                      aria-label={(expanded ? labels.collapseGroup : labels.expandGroup).replace(
                        "{name}",
                        group.label,
                      )}
                      className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[12px] font-medium text-muted-foreground transition-colors hover:text-foreground"
                    >
                      <ChevronRight
                        className={cn(
                          "h-3 w-3 shrink-0 transition-transform duration-150",
                          expanded && "rotate-90",
                        )}
                        aria-hidden="true"
                      />
                      <GroupIcon
                        className={cn(
                          "h-3.5 w-3.5 shrink-0",
                          group.isGeneral ? "text-muted-foreground/80" : "text-primary/75",
                        )}
                        aria-hidden="true"
                      />
                      <span className="truncate">{group.label}</span>
                      <span className="ml-auto shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-[10px] font-medium leading-none tabular-nums text-muted-foreground group-hover/ws:opacity-0">
                        {group.rooms.length}
                      </span>
                    </button>
                  </CollapsibleTrigger>

                  {(onCreateRoomInWorkspace || onCreateRoom) && (
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          disabled={!canCreate}
                          aria-label={createLabel}
                          onClick={(event) => {
                            event.stopPropagation();
                            handleCreateInWorkspace(group.cwd);
                          }}
                          className={cn(
                            "absolute right-1.5 top-1/2 h-5 w-5 -translate-y-1/2 shrink-0 rounded-md text-muted-foreground",
                            "opacity-0 transition-opacity duration-100 hover:bg-primary/10 hover:text-primary",
                            "focus-visible:opacity-100 group-hover/ws:opacity-100",
                          )}
                        >
                          <MessageSquarePlus className="h-3.5 w-3.5" aria-hidden="true" />
                        </Button>
                      </TooltipTrigger>
                      <TooltipContent side="right" className="text-xs">
                        {createLabel}
                      </TooltipContent>
                    </Tooltip>
                  )}
                </div>

                <CollapsibleContent className="flex flex-col gap-0.5 pl-1">
                  {group.rooms.map(renderRow)}
                </CollapsibleContent>
              </Collapsible>
            );
          })}

          {/* Empty states */}
          {!loading && grouped.totalMatchedCount === 0 && (
            <div className="px-3 py-8 text-center text-xs text-muted-foreground">
              {isSearching ? labels.emptySearch : labels.emptyActive}
            </div>
          )}

          {/* Archived group — collapsed by default */}
          {grouped.archivedRooms.length > 0 && (
            <Collapsible
              open={isGroupExpanded(ARCHIVED_GROUP_KEY)}
              onOpenChange={(open) => setGroupOpen(ARCHIVED_GROUP_KEY, open)}
              className="mt-2"
              data-workspace-group="archived"
            >
              <Separator className="mb-2 opacity-60" />
              <div className="flex items-center px-1.5 py-1">
                <CollapsibleTrigger asChild>
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 items-center gap-1.5 rounded-md px-1 py-0.5 text-left text-[11px] font-medium text-muted-foreground hover:text-foreground"
                  >
                    <ChevronRight
                      className={cn(
                        "h-3 w-3 shrink-0 transition-transform duration-150",
                        isGroupExpanded(ARCHIVED_GROUP_KEY) && "rotate-90",
                      )}
                      aria-hidden="true"
                    />
                    <Archive className="h-3 w-3 shrink-0" aria-hidden="true" />
                    <span className="truncate">{labels.archivedGroup}</span>
                    <span className="ml-auto rounded-full bg-muted px-1.5 py-0.5 text-[10px] font-medium leading-none tabular-nums">
                      {grouped.archivedRooms.length}
                    </span>
                  </button>
                </CollapsibleTrigger>
              </div>
              <CollapsibleContent className="flex flex-col gap-0.5 pl-1">
                {grouped.archivedRooms.map(renderRow)}
              </CollapsibleContent>
            </Collapsible>
          )}
        </div>
      </div>

      {/* Bottom-pinned Settings gear entry */}
      {onOpenSettings && (
        <div className="border-t border-border/60 p-2">
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                aria-label={labels.settingsTitle}
                data-open-settings=""
                onClick={onOpenSettings}
                className="h-8 w-full justify-start gap-2 rounded-lg px-2.5 text-xs font-medium text-muted-foreground hover:bg-muted/80 hover:text-foreground"
              >
                <Settings className="h-4 w-4 shrink-0" aria-hidden="true" />
                <span className="truncate">{labels.settings}</span>
              </Button>
            </TooltipTrigger>
            <TooltipContent side="right" className="text-xs">
              {labels.settingsTitle}
            </TooltipContent>
          </Tooltip>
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
