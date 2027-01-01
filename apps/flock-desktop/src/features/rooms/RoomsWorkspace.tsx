import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { Check, Pencil, Pin, PinOff, Search, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { TITLEBAR_CENTER_ID, TITLEBAR_RIGHT_ID } from "../../app/TitleBar";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  GoalDetail,
  MessageSearchHit,
  PeerModelsResponse,
  PeerStatusSummary,
  Room,
  SendMessageRequest,
  SessionRef,
} from "../../types";
import {
  RoomOverviewCard,
  getOverviewMessages,
  type OverviewRoomPatch,
  type OverviewRoomUsage,
} from "./overview";
import {
  RoomsSidebar,
  deriveRoomStatusIndex,
  getSidebarMessages,
  type RoomApprovalLike,
} from "./sidebar";
import { ChannelTabsBar, messageChannelId, useRoomChannels, type ListRoomChannels } from "./channels";

const noMessages: ChatMessage[] = [];

export interface RoomsWorkspaceSlotContext {
  room: Room | null;
  channelId: string;
  channelMessageCount: number;
  channelMemberIds?: string[];
  sendTarget: Pick<SendMessageRequest, "channel_id" | "channel_peers">;
  onChannelSent: (channelId: string) => void;
  /** Source links supply source_message_id; search also knows the full hit. */
  jumpToMessage: (messageId: string, hit?: MessageSearchHit) => void;
  revealMessageChannel: (message: ChatMessage) => void;
  searchOpen: boolean;
  setSearchOpen: (open: boolean) => void;
  overviewPinned: boolean;
  setOverviewPinned: (pinned: boolean) => void;
  onCreateRoomInWorkspace: (cwd: string) => void;
}

export interface RoomsWorkspaceProps {
  rooms: readonly Room[];
  selectedRoomId: string;
  messages?: readonly ChatMessage[];
  listRoomChannels?: ListRoomChannels;
  localNodeId?: string;
  onLocateMessage?: (messageId: string, hit?: MessageSearchHit) => void;
  onChannelChange?: () => void;
  onChannelActive?: (roomId: string, channelId: string) => void;
  peers: readonly PeerStatusSummary[];
  sessions?: readonly SessionRef[];
  deliveries?: readonly DeliveryRecord[];
  pendingApprovals?: readonly RoomApprovalLike[];
  approvalAlerts?: readonly ApprovalBlockedPayload[];
  activeStreamRoomIds?: ReadonlySet<string> | readonly string[];
  peerAvatars?: Readonly<Record<string, string>>;
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  modelsLoading?: boolean;
  roomUsage?: OverviewRoomUsage | null;
  messageCount?: number;
  goalDetail?: GoalDetail | null;
  locale?: string;
  online?: boolean;
  canManage?: boolean;
  sleeping?: boolean;
  loading?: boolean;
  refreshing?: boolean;
  error?: string | null;
  onRetry?: () => void;
  /** Optional external DOM mount point inside the top `TitleBar` center slot. */
  titleBarSlot?: HTMLElement | null;
  /** Optional external DOM mount point inside the top `TitleBar` right slot. */
  titleBarRightSlot?: HTMLElement | null;
  /** Controlled sidebar collapsed state (optional). */
  sidebarCollapsed?: boolean;
  /** Callback to navigate to a room. */
  onSelectRoom: (roomId: string) => void;
  /** Callback to open SettingsCenter (bottom-left gear button). */
  onOpenSettings?: () => void;
  /** Callback to create a new room (optionally pre-filling `default_cwd`). */
  onCreateRoomInWorkspace?: (cwd: string) => void;
  /** Callback to update room (title rename, members, peer_models, cloud opt-in, archive). */
  onUpdateRoom: (roomId: string, patch: OverviewRoomPatch) => Promise<void>;
  /** Callback to permanently delete a room. */
  onDeleteRoom: (roomId: string) => Promise<void>;
  /** Callback to open the linked Goal detail view. */
  onOpenGoal?: (goalId: string) => void;
  onCreateRoomGoal?: (room: Room) => void;
  /** Callback to open ScheduleDialog prefilled from the current room. */
  onScheduleFromRoom?: (room: Room) => void;
  /** Newly created or focused room ID to auto-expand its workspace group & highlight. */
  highlightedRoomId?: string | null;
  /** Optional render slot for the sticky room summary card below the header. */
  renderSummary?: (ctx: RoomsWorkspaceSlotContext) => ReactNode;
  /** Optional render slot for the collapsible search bar (default hidden). */
  renderSearchBar?: (ctx: RoomsWorkspaceSlotContext) => ReactNode;
  /** Optional render slot for the main timeline/messages stream + inline approvals. */
  renderTimeline?: (ctx: RoomsWorkspaceSlotContext) => ReactNode;
  /** Optional render slot for the floating composer island at bottom. */
  renderComposer?: (ctx: RoomsWorkspaceSlotContext) => ReactNode;
  /** Fallback children rendered inside the main pane when `renderTimeline` is omitted. */
  children?: ReactNode;
  className?: string;
}

export function RoomsWorkspace({
  rooms,
  selectedRoomId,
  messages = noMessages,
  listRoomChannels,
  localNodeId,
  onLocateMessage,
  onChannelChange,
  onChannelActive,
  peers,
  sessions,
  deliveries,
  pendingApprovals,
  approvalAlerts,
  activeStreamRoomIds,
  peerAvatars,
  peerModelsById,
  modelsLoading = false,
  roomUsage = null,
  messageCount = 0,
  goalDetail,
  locale = "zh-CN",
  online = true,
  canManage = true,
  sleeping = false,
  loading = false,
  refreshing = false,
  error = null,
  onRetry,
  titleBarSlot = null,
  titleBarRightSlot = null,
  sidebarCollapsed = false,
  onSelectRoom,
  onOpenSettings,
  onCreateRoomInWorkspace,
  onUpdateRoom,
  onDeleteRoom,
  onOpenGoal,
  onCreateRoomGoal,
  onScheduleFromRoom,
  highlightedRoomId = null,
  renderSummary,
  renderSearchBar,
  renderTimeline,
  renderComposer,
  children,
  className,
}: RoomsWorkspaceProps) {
  const overviewLabels = getOverviewMessages(locale);
  const sidebarLabels = getSidebarMessages(locale);
  const canRead = online && !sleeping;
  const canEdit = canRead && canManage;

  // Search strip and floating overview panel both start CLOSED by default.
  const [searchOpen, setSearchOpen] = useState(false);
  const [overviewPinned, setOverviewPinned] = useState(false);
  const [autoCenterSlot, setAutoCenterSlot] = useState<HTMLElement | null>(null);
  const [autoRightSlot, setAutoRightSlot] = useState<HTMLElement | null>(null);

  useEffect(() => {
    if (typeof document === "undefined") return;
    if (!titleBarSlot) {
      setAutoCenterSlot(document.getElementById(TITLEBAR_CENTER_ID));
    }
    if (!titleBarRightSlot) {
      setAutoRightSlot(document.getElementById(TITLEBAR_RIGHT_ID));
    }
  }, [titleBarSlot, titleBarRightSlot]);

  const resolvedCenterSlot = titleBarSlot ?? autoCenterSlot;
  const resolvedRightSlot = titleBarRightSlot ?? autoRightSlot;
  const usingExternalTitleBar = Boolean(resolvedCenterSlot);

  // Inline title editing state for the central TitleBar slot.
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState("");
  const [savingTitle, setSavingTitle] = useState(false);
  const titleInputRef = useRef<HTMLInputElement | null>(null);

  const currentRoom = useMemo(
    () => rooms.find((room) => room.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId],
  );

  const panelId = useId();
  const { tabs, active, members, recipients, select, sendTarget, onChannelSent } = useRoomChannels(
    currentRoom, peers, messages, canRead ? listRoomChannels : undefined, localNodeId,
  );
  useLayoutEffect(() => {
    if (currentRoom) onChannelActive?.(currentRoom.id, sendTarget.channel_peers ? `draft:${active.id}` : active.id);
  }, [currentRoom?.id, active.id, !!sendTarget.channel_peers, onChannelActive]);
  const revealMessageChannel = useCallback((message: ChatMessage) => {
    const channel = messageChannelId(message);
    if (message.room_id === selectedRoomId && channel !== active.id) select(channel);
  }, [selectedRoomId, active.id, select]);

  // Commit the target tab before asking the timeline to locate a source or search hit.
  // For older messages the timeline can resolve the channel after expanding history.
  const [pendingJump, setPendingJump] = useState<{
    roomId: string; messageId: string; hit?: MessageSearchHit;
  } | null>(null);
  const jumpToMessage = useCallback((messageId: string, hit?: MessageSearchHit) => {
    if (!messageId || (hit && hit.message.id !== messageId)) return;
    const target = hit?.message ?? messages.find(m => m.room_id === selectedRoomId && m.id === messageId);
    if (target) revealMessageChannel(target);
    setPendingJump({ roomId: selectedRoomId, messageId, hit });
  }, [messages, selectedRoomId, revealMessageChannel]);
  useLayoutEffect(() => {
    if (!pendingJump) return;
    setPendingJump(null);
    if (pendingJump.roomId === selectedRoomId) onLocateMessage?.(pendingJump.messageId, pendingJump.hit);
  }, [pendingJump, selectedRoomId, onLocateMessage]);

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

  const currentStatus = currentRoom ? statusIndex.get(currentRoom.id) : undefined;

  // Reset inline rename & search when switching rooms.
  useEffect(() => {
    setEditingTitle(false);
    setTitleDraft("");
    setSearchOpen(false);
  }, [selectedRoomId]);

  useEffect(() => {
    if (editingTitle) {
      requestAnimationFrame(() => {
        titleInputRef.current?.focus();
        titleInputRef.current?.select();
      });
    }
  }, [editingTitle]);

  const startRename = useCallback(() => {
    if (!currentRoom || !canEdit) return;
    setTitleDraft(currentRoom.title || "");
    setEditingTitle(true);
  }, [currentRoom, canEdit]);

  const cancelRename = useCallback(() => {
    setEditingTitle(false);
    setTitleDraft("");
  }, []);

  const commitRename = useCallback(async () => {
    if (!currentRoom || savingTitle || !canEdit) return;
    const trimmed = titleDraft.trim();
    if (!trimmed || trimmed === currentRoom.title) {
      cancelRename();
      return;
    }
    setSavingTitle(true);
    try {
      await onUpdateRoom(currentRoom.id, { title: trimmed });
      setEditingTitle(false);
      setTitleDraft("");
    } catch {
      // Keep draft so user can retry or cancel.
    } finally {
      setSavingTitle(false);
    }
  }, [currentRoom, savingTitle, titleDraft, onUpdateRoom, cancelRename, canEdit]);

  const handleTitleKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "Enter") {
      event.preventDefault();
      void commitRename();
    } else if (event.key === "Escape") {
      event.preventDefault();
      cancelRename();
    }
  };

  const handleCreateInWorkspace = useCallback(
    (cwd: string) => {
      onCreateRoomInWorkspace?.(cwd);
    },
    [onCreateRoomInWorkspace],
  );

  const handleArchiveRoom = useCallback(
    async (roomId: string, archived: boolean) => {
      await onUpdateRoom(roomId, { archived });
      if (archived && roomId === selectedRoomId) {
        const nextActive = rooms.find(
          (room) => !room.archived && room.id !== roomId,
        );
        if (nextActive) onSelectRoom(nextActive.id);
      }
    },
    [onUpdateRoom, rooms, selectedRoomId, onSelectRoom],
  );

  const slotContext: RoomsWorkspaceSlotContext = useMemo(
    () => ({
      room: currentRoom,
      channelId: active.id,
      channelMessageCount: active.count,
      channelMemberIds: recipients,
      sendTarget,
      onChannelSent,
      jumpToMessage,
      revealMessageChannel,
      searchOpen,
      setSearchOpen,
      overviewPinned,
      setOverviewPinned,
      onCreateRoomInWorkspace: handleCreateInWorkspace,
    }),
    [currentRoom, active.id, active.count, recipients, sendTarget, onChannelSent, jumpToMessage,
      revealMessageChannel, searchOpen, overviewPinned, handleCreateInWorkspace],
  );

  const roomDisplayTitle =
    currentRoom?.title?.trim() || sidebarLabels.untitledRoom;

  // Central TitleBar title slot (supports single-click or double-click rename).
  const centralTitleNode = currentRoom ? (
    editingTitle ? (
      <div className="flex max-w-[380px] items-center gap-1">
        <Input
          ref={titleInputRef}
          value={titleDraft}
          disabled={savingTitle}
          aria-label={overviewLabels.renameLabel}
          onChange={(event) => setTitleDraft(event.target.value)}
          onKeyDown={handleTitleKeyDown}
          onBlur={() => void commitRename()}
          className="h-7 min-w-[140px] max-w-[300px] rounded-md border-primary/40 bg-background/90 px-2 text-center text-[13px] font-semibold"
        />
        <Button
          type="button"
          variant="ghost"
          size="icon"
          aria-label={overviewLabels.renameSave}
          disabled={savingTitle}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => void commitRename()}
          className="h-6 w-6 rounded-md text-primary"
        >
          <Check className="h-3.5 w-3.5" aria-hidden="true" />
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          aria-label={overviewLabels.renameCancel}
          disabled={savingTitle}
          onMouseDown={(event) => event.preventDefault()}
          onClick={cancelRename}
          className="h-6 w-6 rounded-md text-muted-foreground"
        >
          <X className="h-3.5 w-3.5" aria-hidden="true" />
        </Button>
      </div>
    ) : (
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            disabled={!canEdit}
            onClick={startRename}
            onDoubleClick={startRename}
            data-room-title-trigger=""
            className={cn(
              "group/title flex max-w-[420px] items-center gap-1.5 rounded-lg px-2.5 py-1",
              "text-[13px] font-semibold tracking-[-0.01em] text-foreground transition-colors",
              canEdit && "hover:bg-muted/70",
            )}
          >
            <span className="truncate">{roomDisplayTitle}</span>
            {canEdit && (
              <Pencil
                className="h-3 w-3 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover/title:opacity-100"
                aria-hidden="true"
              />
            )}
          </button>
        </TooltipTrigger>
        <TooltipContent side="bottom" className="text-xs">
          {overviewLabels.renameHint}
        </TooltipContent>
      </Tooltip>
    )
  ) : null;

  const rightHeaderActions = currentRoom ? (
    <div className="flex items-center gap-1">
      {renderSearchBar && (
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="icon"
              aria-label={overviewLabels.searchToggle}
              aria-pressed={searchOpen}
              onClick={() => setSearchOpen((open) => !open)}
              className={cn(
                "h-7 w-7 rounded-lg text-muted-foreground hover:text-foreground",
                searchOpen && "bg-primary/12 text-primary hover:bg-primary/18",
              )}
            >
              <Search className="h-3.5 w-3.5" aria-hidden="true" />
            </Button>
          </TooltipTrigger>
          <TooltipContent side="bottom" className="text-xs">
            {overviewLabels.searchToggle}
          </TooltipContent>
        </Tooltip>
      )}

      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            data-overview-pin-toggle=""
            aria-label={
              overviewPinned
                ? overviewLabels.unpinOverview
                : overviewLabels.pinOverview
            }
            aria-pressed={overviewPinned}
            onClick={() => setOverviewPinned((pinned) => !pinned)}
            className={cn(
              "h-7 w-7 rounded-lg text-muted-foreground hover:text-foreground",
              overviewPinned &&
                "bg-primary/12 text-primary hover:bg-primary/18 hover:text-primary",
            )}
          >
            {overviewPinned ? (
              <PinOff className="h-3.5 w-3.5" aria-hidden="true" />
            ) : (
              <Pin className="h-3.5 w-3.5" aria-hidden="true" />
            )}
          </Button>
        </TooltipTrigger>
        <TooltipContent side="bottom" className="text-xs">
          {overviewPinned
            ? overviewLabels.unpinOverview
            : overviewLabels.pinOverview}
        </TooltipContent>
      </Tooltip>
    </div>
  ) : null;

  return (
    <TooltipProvider delayDuration={250}>
      {/* Portal centered room title & right actions into host TitleBar slots when present */}
      {resolvedCenterSlot && centralTitleNode
        ? createPortal(centralTitleNode, resolvedCenterSlot)
        : null}
      {resolvedRightSlot && rightHeaderActions
        ? createPortal(rightHeaderActions, resolvedRightSlot)
        : null}

      <div
        data-rooms-workspace=""
        className={cn(
          "relative flex h-full min-h-0 w-full overflow-hidden bg-background text-foreground",
          className,
        )}
      >
        {/* Left Sidebar: workspace-grouped 2-line room list + bottom Settings gear */}
        {!sidebarCollapsed && (
          <RoomsSidebar
            rooms={rooms}
            selectedRoomId={selectedRoomId}
            peers={peers}
            sessions={sessions}
            deliveries={deliveries}
            pendingApprovals={pendingApprovals}
            approvalAlerts={approvalAlerts}
            activeStreamRoomIds={activeStreamRoomIds}
            peerAvatars={peerAvatars}
            locale={locale}
            canCreate={canEdit}
            loading={loading}
            error={error}
            refreshing={refreshing}
            onRetry={onRetry}
            highlightedRoomId={highlightedRoomId}
            onSelectRoom={onSelectRoom}
            onCreateRoom={
              onCreateRoomInWorkspace
                ? () => handleCreateInWorkspace("")
                : undefined
            }
            onCreateRoomInWorkspace={
              onCreateRoomInWorkspace ? handleCreateInWorkspace : undefined
            }
            onArchiveRoom={canEdit ? handleArchiveRoom : undefined}
            onDeleteRoom={canEdit ? onDeleteRoom : undefined}
            onOpenSettings={onOpenSettings}
          />
        )}

        {/* Right Main Conversation Canvas */}
        <main className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          {/* Compact inline header only when no external TitleBar center slot is mounted */}
          {!usingExternalTitleBar && (
            <header className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-border/70 bg-background px-4">
              <div className="w-[72px] shrink-0" aria-hidden="true" />
              <div className="flex min-w-0 flex-1 items-center justify-center">
                {centralTitleNode}
              </div>
              <div className="flex w-[72px] shrink-0 items-center justify-end">
                {rightHeaderActions}
              </div>
            </header>
          )}
          {usingExternalTitleBar && !resolvedRightSlot && rightHeaderActions && (
            <div className="pointer-events-auto absolute right-3 top-2 z-20 flex items-center gap-1 rounded-lg border border-border/60 bg-background p-0.5 shadow-xs">
              {rightHeaderActions}
            </div>
          )}

          {/* Main content area that smoothly nudges left when the floating Overview card is pinned */}
          <div
            data-overview-shift-container=""
            className={cn(
              "relative flex min-h-0 flex-1 flex-col overflow-hidden",
              "transition-[padding-right] duration-300 ease-[var(--m3-spring-spatial-default)]",
              overviewPinned && currentRoom && "lg:pr-[332px]",
            )}
          >
            {renderSummary && currentRoom && renderSummary(slotContext)}
            {currentRoom && (
              <ChannelTabsBar
                key={currentRoom.id} tabs={tabs} activeId={active.id} members={members}
                locale={locale} panelId={panelId}
                onSelect={(id, peerIds) => {
                  if (id === active.id) return;
                  setPendingJump(null);
                  select(id, peerIds);
                  onChannelChange?.();
                }}
              />
            )}

            {/* Optional collapsible search strip (default hidden) */}
            {searchOpen && renderSearchBar && (
              <div className="shrink-0 border-b border-border/60 bg-background px-4 py-2">
                <div className="mx-auto w-full max-w-[800px]">
                  {renderSearchBar(slotContext)}
                </div>
              </div>
            )}

            {/* Stream / Timeline region */}
            <div className="min-h-0 flex-1 overflow-hidden"
              id={panelId} role={currentRoom ? "tabpanel" : undefined}
              aria-labelledby={currentRoom ? `${panelId}-tab` : undefined}>
              {renderTimeline ? renderTimeline(slotContext) : children}
            </div>

            {/* Bottom floating Composer island slot */}
            {renderComposer && (
              <div className="shrink-0 px-4 pb-4 pt-2">
                {renderComposer(slotContext)}
              </div>
            )}
          </div>

          {/* Mobile/narrow backdrop for floating overview card */}
          {overviewPinned && currentRoom && (
            <div
              aria-hidden="true"
              onClick={() => setOverviewPinned(false)}
              className="fixed inset-0 z-30 bg-[var(--backdrop)] lg:hidden"
            />
          )}

          {/* Antigravity Overview-style floating rounded bg-popover card (below header, never touching edges) */}
          {overviewPinned && currentRoom && (
            <div
              className={cn(
                "m3-panel-enter pointer-events-none fixed bottom-4 right-4 z-40 flex w-[308px] max-w-[calc(100vw-2rem)] flex-col lg:absolute lg:bottom-3 lg:right-3",
                usingExternalTitleBar ? "top-[58px] lg:top-3" : "top-[56px] lg:top-[56px]",
              )}
            >
              <RoomOverviewCard
                key={currentRoom.id}
                room={currentRoom}
                peers={peers}
                peerAvatars={peerAvatars}
                peerModelsById={peerModelsById}
                modelsLoading={modelsLoading}
                roomUsage={roomUsage}
                statusInfo={currentStatus}
                messageCount={messageCount}
                goalDetail={goalDetail}
                locale={locale}
                disabled={!canEdit}
                onUpdateRoom={onUpdateRoom}
                onOpenGoal={onOpenGoal}
                onCreateRoomGoal={onCreateRoomGoal}
                onScheduleFromRoom={onScheduleFromRoom}
                onClose={() => setOverviewPinned(false)}
                className="pointer-events-auto h-full max-h-full"
              />
            </div>
          )}
        </main>
      </div>
    </TooltipProvider>
  );
}
