import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { ArrowDown, Loader2 } from "lucide-react";
import { api } from "../api";
import {
  NewRoomDialog,
  RoomComposer,
} from "../features/rooms/composer";
import { orderedRoomMessages } from "../features/rooms/stream/view";
import { buildRoomSchedulePrefill } from "../features/rooms/schedulePrefill";
import { ScheduleDialog } from "../features/schedules/ScheduleDialog";
import { scheduleMessages } from "../features/schedules/messages";
import { groupDeliveries } from "../features/rooms/timeline/view/DeliveryGroup";
import { createDeliveryLock } from "../features/rooms/timeline/model";
import { roomMessages as timelineLabels } from "../features/rooms/timeline/view/messages";
import { copyToClipboard, openSession } from "../features/rooms/timeline/view/session";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { ConfirmDialog } from "./ui/AlertDialog";
import { composing } from "./ui/keyboard";
import type {
  ChatMessage,
  CreateScheduleRequest,
  MessageSearchHit,
  Room,
} from "../types";
import {
  ACTIVE_DELIVERY_STATUSES,
  type RoomFilterMode,
  type RoomSortMode,
  type RoomsViewProps,
} from "./rooms/types";
import {
  filterAndSortRooms,
  findReplyQuote,
  getRoomUnreadCount,
  mapComposerSendPayload,
  mapCreateWorktreePayload,
  nextRoomMembers,
  normalizeEpochMs,
  resolveSenderDisplay,
} from "./rooms/utils";
import { RoomSidebar } from "./rooms/RoomSidebar";
import { RoomHeader } from "./rooms/RoomHeader";
import { RoomTimeline } from "./rooms/RoomTimeline";
import { RoomInspector } from "./rooms/RoomInspector";

export {
  findReplyQuote,
  mapComposerSendPayload,
  mapCreateWorktreePayload,
  nextRoomMembers,
  resolveSenderDisplay,
};
export type { RoomsViewProps };

export const RoomsView: React.FC<RoomsViewProps> = ({
  rooms,
  selectedRoomId,
  onSelectRoom,
  onCreateRoom,
  messages,
  deliveries,
  peers,
  sessions,
  liveStreams,
  recentWorkRecords,
  approvalAlerts,
  paused,
  onUpdateRoom,
  onSendRoomMessage,
  onCreateWorktree,
  onDeleteRoom,
  onCancelDelivery,
  onRetryDelivery,
  deliveryLock: sharedLock,
  peerAvatars,
  goalDetail,
  onOpenGoal,
  onCreateSchedule,
  onOpenSchedule,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const chatLocale = resolvedLocale === "zh-CN" ? "zh" : "en";
  const [newRoomOpen, setNewRoomOpen] = useState(false);
  const [scheduleOpen, setScheduleOpen] = useState(false);
  const [scheduleToast, setScheduleToast] = useState<{ text: string; scheduleId?: string } | null>(null);
  const [replyTo, setReplyTo] = useState<ChatMessage | null>(null);
  const [roomChatError, setRoomChatError] = useState<string | null>(null);

  const [filterMode, setFilterMode] = useState<RoomFilterMode>("active");
  const [sortMode, setSortMode] = useState<RoomSortMode>("recent");
  const [roomQuery, setRoomQuery] = useState("");
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);

  const [editingRoomTitle, setEditingRoomTitle] = useState(false);
  const [draftRoomTitle, setDraftRoomTitle] = useState("");
  const [roomActions] = useState(createDeliveryLock);
  const busyRooms = useSyncExternalStore(
    roomActions.subscribe,
    roomActions.getSnapshot,
    roomActions.getSnapshot,
  );
  const roomActionBusy = busyRooms.has(selectedRoomId);
  const [deleteTargetRoom, setDeleteTargetRoom] = useState<Room | null>(null);
  const [copiedRoomId, setCopiedRoomId] = useState<string | null>(null);

  const [searchQuery, setSearchQuery] = useState("");
  const [searchScope, setSearchScope] = useState<"all" | "current">("all");
  const [searching, setSearching] = useState(false);
  const [searchHits, setSearchHits] = useState<MessageSearchHit[] | null>(null);
  const [lastSearchedQuery, setLastSearchedQuery] = useState("");
  const [searchError, setSearchError] = useState("");

  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const [localLock] = useState(createDeliveryLock);
  const deliveryLock = sharedLock ?? localLock;
  const busyDeliveries = useSyncExternalStore(
    deliveryLock.subscribe,
    deliveryLock.getSnapshot,
    deliveryLock.getSnapshot,
  );

  const [showScrollToBottom, setShowScrollToBottom] = useState(false);
  const [pendingNewCount, setPendingNewCount] = useState(0);
  const [highlightedMessageId, setHighlightedMessageId] = useState<string | null>(null);
  const [cloudOptInOverrides, setCloudOptInOverrides] = useState(new Map<string, string[]>());
  const [lastSeenByRoom, setLastSeenByRoom] = useState<Map<string, number>>(() => new Map());

  const timelineRef = useRef<HTMLDivElement | null>(null);
  const stickyBottomRef = useRef(true);
  const lastScrollTopRef = useRef(0);
  const smoothScrollingRef = useRef(false);
  const lastRoomIdRef = useRef(selectedRoomId);
  const lastMessageCountRef = useRef(0);
  const toastTimerRef = useRef<number | null>(null);
  const copiedRoomTimerRef = useRef<number | null>(null);
  const highlightTimerRef = useRef<number | null>(null);
  const searchRequest = useRef<AbortController | null>(null);

  useLayoutEffect(() => {
    setSearchHits(null);
    setSearchError("");
    setSearching(false);
    if (!selectedRoomId) setSearchScope("all");
    return () => {
      searchRequest.current?.abort();
      searchRequest.current = null;
    };
  }, [searchQuery, searchScope, selectedRoomId]);

  // Each visit to a room ID is isolated so late async completions never affect a newer visit.
  const visit = useMemo(() => ({ active: false }), [selectedRoomId]);
  const showArchived = filterMode !== "active";
  const latest = useRef({ rooms, showArchived });
  useLayoutEffect(() => {
    latest.current = { rooms, showArchived };
  }, [rooms, showArchived]);

  useLayoutEffect(() => {
    visit.active = true;
    setToastMessage(null);
    setCopiedRoomId(null);
    setDeleteTargetRoom(null);
    setHighlightedMessageId(null);
    return () => {
      visit.active = false;
      if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
      if (copiedRoomTimerRef.current !== null) window.clearTimeout(copiedRoomTimerRef.current);
      if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
    };
  }, [visit]);

  const showToast = useCallback(
    (msg: string) => {
      if (!visit.active) return;
      setToastMessage(msg);
      if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
      toastTimerRef.current = window.setTimeout(() => {
        setToastMessage(null);
        toastTimerRef.current = null;
      }, 3200);
    },
    [visit],
  );

  const currentRoom = useMemo(
    () => rooms.find((r) => r.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId],
  );

  const inspectorVisible = Boolean(currentRoom && inspectorOpen);
  useEffect(() => {
    if (!inspectorVisible || newRoomOpen || deleteTargetRoom) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || composing(event)) return;
      if (window.innerWidth < 1440) setInspectorOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [inspectorVisible, newRoomOpen, deleteTargetRoom]);

  useLayoutEffect(() => {
    setEditingRoomTitle(false);
    setDraftRoomTitle(currentRoom?.title || selectedRoomId);
    setReplyTo(null);
    setRoomChatError(null);
    setScheduleOpen(false);
  }, [selectedRoomId]);

  useEffect(() => {
    if (!editingRoomTitle) {
      setDraftRoomTitle(currentRoom?.title || selectedRoomId);
    }
  }, [currentRoom?.title, selectedRoomId, editingRoomTitle]);

  const archivedCount = useMemo(
    () => rooms.filter((r) => r.archived).length,
    [rooms],
  );

  const visibleRooms = useMemo(
    () => filterAndSortRooms(rooms, filterMode, sortMode, roomQuery),
    [rooms, filterMode, sortMode, roomQuery],
  );

  const roomMessages = useMemo(
    () => orderedRoomMessages(selectedRoomId, messages),
    [messages, selectedRoomId],
  );

  const deliveriesByMessage = useMemo(
    () => groupDeliveries(selectedRoomId, deliveries),
    [deliveries, selectedRoomId],
  );

  const activeRoomDeliveriesCount = useMemo(
    () =>
      deliveries.filter(
        (d) => d.room_id === selectedRoomId && ACTIVE_DELIVERY_STATUSES.has(d.status),
      ).length,
    [deliveries, selectedRoomId],
  );

  const unreadCounts = useMemo(() => {
    const map = new Map<string, number>();
    for (const r of rooms) {
      const count = getRoomUnreadCount(r.id, messages, lastSeenByRoom);
      if (count > 0) map.set(r.id, count);
    }
    return map;
  }, [rooms, messages, lastSeenByRoom]);

  useEffect(() => {
    if (!selectedRoomId) return;
    const latestTs = roomMessages.reduce(
      (max, m) => Math.max(max, normalizeEpochMs(m.created_at)),
      0,
    );
    const roomUpdatedMs = currentRoom?.updated_at ? normalizeEpochMs(currentRoom.updated_at) : 0;
    setLastSeenByRoom((prev) => {
      const current = prev.get(selectedRoomId) ?? 0;
      const nextTs = Math.max(current, latestTs, roomUpdatedMs);
      if (prev.has(selectedRoomId) && nextTs === current) return prev;
      const next = new Map(prev);
      next.set(selectedRoomId, nextTs);
      return next;
    });
  }, [selectedRoomId, roomMessages, currentRoom?.updated_at]);

  const cloudPullPeers = useMemo(
    () =>
      peers.filter(
        (p) => p.endpoint.kind === "cloud_pull" || p.harness_kind === "cloud",
      ),
    [peers],
  );

  const currentCloudOptIn = useMemo(() => {
    if (!currentRoom) return [];
    return (
      cloudOptInOverrides.get(currentRoom.id) ??
      currentRoom.cloud_opt_in_peers ??
      []
    );
  }, [currentRoom, cloudOptInOverrides]);

  const showCloudOptInSection =
    Boolean(selectedRoomId && currentRoom) &&
    (cloudPullPeers.length > 0 || currentCloudOptIn.length > 0);

  const orphanCloudOptInIds = useMemo(
    () =>
      currentCloudOptIn.filter(
        (id) => !cloudPullPeers.some((p) => p.id === id),
      ),
    [currentCloudOptIn, cloudPullPeers],
  );

  const activeStreams = useMemo(
    () =>
      Object.values(liveStreams).filter(
        (s) =>
          s.room_id === selectedRoomId &&
          (s.text.length > 0 || s.steps.length > 0),
      ),
    [liveStreams, selectedRoomId],
  );

  const roomApprovalAlerts = useMemo(
    () => approvalAlerts.filter((a) => a.room_id === selectedRoomId),
    [approvalAlerts, selectedRoomId],
  );

  const streamScrollSignature = useMemo(
    () =>
      activeStreams
        .map(
          (s) =>
            `${s.key}:${s.text.length}:${s.steps
              .map(
                (st) =>
                  `${st.kind}:${st.text?.length ?? 0}:${st.tool_input?.length ?? 0}:${st.tool_output?.length ?? 0}`,
              )
              .join(",")}`,
        )
        .join("|"),
    [activeStreams],
  );

  const scrollToBottom = useCallback((behavior: ScrollBehavior = "auto") => {
    const el = timelineRef.current;
    if (!el) return;
    stickyBottomRef.current = true;
    setShowScrollToBottom((prev) => (prev ? false : prev));
    setPendingNewCount(0);
    if (behavior === "smooth") {
      smoothScrollingRef.current = true;
      el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
    } else {
      smoothScrollingRef.current = false;
      el.scrollTop = el.scrollHeight;
      lastScrollTopRef.current = el.scrollTop;
    }
  }, []);

  const handleTimelineWheel = useCallback((e: React.WheelEvent<HTMLDivElement>) => {
    if (e.deltaY < 0) {
      const el = timelineRef.current;
      if (!el || el.scrollHeight - el.clientHeight <= 48) return;
      const target = e.target as HTMLElement | null;
      const innerPre = target?.closest(
        ".work-step-thinking-text, .work-step-code, .gm-md-code-pre",
      ) as HTMLElement | null;
      if (innerPre && innerPre.scrollTop > 0 && innerPre.scrollHeight > innerPre.clientHeight) {
        return;
      }
      smoothScrollingRef.current = false;
      stickyBottomRef.current = false;
      setShowScrollToBottom((prev) => (prev ? prev : true));
    }
  }, []);

  const handleTimelineScroll = useCallback(() => {
    const el = timelineRef.current;
    if (!el) return;
    const currentTop = el.scrollTop;
    const distanceFromBottom = el.scrollHeight - currentTop - el.clientHeight;
    const atBottom = distanceFromBottom <= 48;

    if (atBottom) {
      smoothScrollingRef.current = false;
      stickyBottomRef.current = true;
      setShowScrollToBottom((prev) => (prev ? false : prev));
      setPendingNewCount(0);
    } else if (!smoothScrollingRef.current && currentTop < lastScrollTopRef.current - 2) {
      stickyBottomRef.current = false;
      setShowScrollToBottom((prev) => (prev ? prev : true));
    } else if (!stickyBottomRef.current) {
      setShowScrollToBottom((prev) => (prev ? prev : true));
    }
    lastScrollTopRef.current = currentTop;
  }, []);

  useLayoutEffect(() => {
    const roomChanged = lastRoomIdRef.current !== selectedRoomId;
    if (roomChanged) {
      lastRoomIdRef.current = selectedRoomId;
      lastMessageCountRef.current = roomMessages.length;
      stickyBottomRef.current = true;
      smoothScrollingRef.current = false;
      setPendingNewCount(0);
    } else if (!stickyBottomRef.current && roomMessages.length > lastMessageCountRef.current) {
      const added = roomMessages.length - lastMessageCountRef.current;
      setPendingNewCount((prev) => prev + added);
    }
    lastMessageCountRef.current = roomMessages.length;

    if (!stickyBottomRef.current) return;
    const el = timelineRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    lastScrollTopRef.current = el.scrollTop;
    setShowScrollToBottom((prev) => (prev ? false : prev));
  }, [roomMessages, deliveriesByMessage, streamScrollSignature, selectedRoomId]);

  const handleJumpToMessage = useCallback((messageId: string) => {
    const container = timelineRef.current;
    if (!container) return;
    const el = Array.from(container.querySelectorAll<HTMLElement>("[data-message-id]")).find(
      (node) => node.dataset.messageId === messageId,
    );
    if (!el) return;
    stickyBottomRef.current = false;
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    setHighlightedMessageId(messageId);
    if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
    highlightTimerRef.current = window.setTimeout(() => {
      setHighlightedMessageId(null);
      highlightTimerRef.current = null;
    }, 1800);
  }, []);

  const handleCopySession = async (sessionId: string) => {
    const ok = await copyToClipboard(sessionId);
    if (ok) showToast(t.rooms.copiedSessionToast);
  };

  const handleCopyMessage = async (content: string) => {
    const ok = await copyToClipboard(content);
    if (ok) showToast(t.rooms.copiedMessageToast);
  };

  const handleCopyRoomId = async (roomId: string) => {
    const ok = await copyToClipboard(roomId);
    if (ok && visit.active) {
      setCopiedRoomId(roomId);
      if (copiedRoomTimerRef.current !== null) window.clearTimeout(copiedRoomTimerRef.current);
      copiedRoomTimerRef.current = window.setTimeout(() => {
        setCopiedRoomId(null);
        copiedRoomTimerRef.current = null;
      }, 1800);
      showToast(t.rooms.copiedRoomIdToast);
    }
  };

  const handleOpenInApp = async (peerId: string, sessionId?: string | null) => {
    showToast(
      await openSession(
        peerId,
        sessionId,
        peers,
        sessions,
        t.rooms,
        timelineLabels[resolvedLocale].copyFailed,
      ),
    );
  };

  const runRoomAction = async (
    id: string,
    action: () => Promise<void>,
    onError?: (error: unknown) => void,
  ) => {
    try {
      await roomActions.run(id, action);
    } catch (error) {
      if (visit.active) onError?.(error);
      showToast(
        error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed,
      );
    }
  };

  const handleSaveRename = async () => {
    const trimmed = draftRoomTitle.trim();
    if (!trimmed || !selectedRoomId || roomActionBusy) return;
    await runRoomAction(selectedRoomId, async () => {
      await onUpdateRoom(selectedRoomId, { title: trimmed });
      if (visit.active) setEditingRoomTitle(false);
    });
  };

  const handleMemberChange = (peerId: string, action: "add" | "remove") => {
    if (!currentRoom || roomActionBusy) return;
    const next = nextRoomMembers(currentRoom.members ?? [], peerId, action);
    if (!next) return;
    setRoomChatError(null);
    void runRoomAction(
      currentRoom.id,
      () => onUpdateRoom(currentRoom.id, { members: next }),
      (error) => setRoomChatError(error instanceof Error ? error.message : String(error)),
    );
  };

  const handleToggleCloudOptIn = async (peerId: string, enabled: boolean) => {
    if (!currentRoom || roomActionBusy) return;
    const roomId = currentRoom.id;
    const next = enabled
      ? Array.from(new Set([...currentCloudOptIn, peerId]))
      : currentCloudOptIn.filter((id) => id !== peerId);
    await runRoomAction(roomId, async () => {
      setCloudOptInOverrides((prev) => new Map(prev).set(roomId, next));
      try {
        await onUpdateRoom(roomId, { cloud_opt_in_peers: next });
        showToast(t.rooms.cloudOptInSavedToast);
      } catch (err) {
        showToast(
          fmt(t.rooms.cloudOptInFailedToast, {
            error: err instanceof Error ? err.message : String(err),
          }),
        );
      } finally {
        setCloudOptInOverrides((prev) => {
          const updated = new Map(prev);
          updated.delete(roomId);
          return updated;
        });
      }
    });
  };

  const handleToggleArchive = async (targetRoom: Room | null = currentRoom) => {
    if (!targetRoom) return;
    const nextArchived = !targetRoom.archived;
    await runRoomAction(targetRoom.id, async () => {
      await onUpdateRoom(targetRoom.id, { archived: nextArchived });
      if (
        visit.active &&
        nextArchived &&
        !latest.current.showArchived &&
        targetRoom.id === selectedRoomId
      ) {
        const nextActive = latest.current.rooms.find(
          (r) => !r.archived && r.id !== targetRoom.id,
        );
        onSelectRoom(nextActive?.id ?? "");
      }
    });
  };

  const handleConfirmDeleteRoom = async () => {
    if (!deleteTargetRoom) return;
    await runRoomAction(deleteTargetRoom.id, async () => {
      await onDeleteRoom(deleteTargetRoom.id);
      if (visit.active) setDeleteTargetRoom(null);
    });
  };

  const handleSearchMessages = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const q = searchQuery.trim();
    searchRequest.current?.abort();
    searchRequest.current = null;
    setSearchError("");
    if (!q) {
      setSearching(false);
      setSearchHits(null);
      setLastSearchedQuery("");
      return;
    }
    const request = new AbortController();
    searchRequest.current = request;
    setSearching(true);
    try {
      const hits = await api.searchMessages(
        q,
        searchScope === "current" && selectedRoomId ? selectedRoomId : undefined,
        50,
        { signal: request.signal },
      );
      if (request.signal.aborted) return;
      setSearchHits(hits);
      setLastSearchedQuery(q);
    } catch (error) {
      if (!request.signal.aborted) {
        setSearchError(
          error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed,
        );
      }
    } finally {
      if (request === searchRequest.current) {
        searchRequest.current = null;
        setSearching(false);
      }
    }
  };

  const handleDeliveryAction = async (
    id: string,
    fn?: (deliveryId: string) => Promise<void>,
  ) => {
    if (!fn) return;
    try {
      await deliveryLock.run(id, fn);
    } catch (error) {
      showToast(
        error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed,
      );
    }
  };

  const handleFilterModeChange = (mode: RoomFilterMode) => {
    setFilterMode(mode);
    if (mode === "active" && currentRoom?.archived) {
      const nextActive = rooms.find((r) => !r.archived);
      onSelectRoom(nextActive?.id ?? "");
    }
  };

  const replyLabel = chatLocale === "zh" ? "回复" : "Reply";

  return (
    <div
      className="split-view"
      data-rooms-bento="true"
      data-inspector-open={inspectorVisible}
    >
      <RoomSidebar
        totalRoomsCount={rooms.length}
        visibleRooms={visibleRooms}
        archivedCount={archivedCount}
        selectedRoomId={selectedRoomId}
        filterMode={filterMode}
        sortMode={sortMode}
        roomQuery={roomQuery}
        onFilterModeChange={handleFilterModeChange}
        onSortModeChange={setSortMode}
        onRoomQueryChange={setRoomQuery}
        onSelectRoom={onSelectRoom}
        onOpenNewRoom={onCreateRoom ? () => setNewRoomOpen(true) : undefined}
        onToggleArchive={(room) => void handleToggleArchive(room)}
        onRequestDelete={(room) => setDeleteTargetRoom(room)}
        busyRooms={busyRooms}
        peers={peers}
        peerAvatars={peerAvatars}
        liveStreams={liveStreams}
        unreadCounts={unreadCounts}
        chatLocale={chatLocale}
      />

      <section className="chat-pane rooms-chat-pane">
        <RoomHeader
          currentRoom={currentRoom}
          selectedRoomId={selectedRoomId}
          messageCount={roomMessages.length}
          streamingCount={activeStreams.length}
          paused={paused}
          editingRoomTitle={editingRoomTitle}
          draftRoomTitle={draftRoomTitle}
          roomActionBusy={roomActionBusy}
          copiedRoomId={copiedRoomId}
          roomChatError={roomChatError}
          peers={peers}
          peerAvatars={peerAvatars}
          searchOpen={searchOpen}
          inspectorOpen={inspectorVisible}
          cloudOptInCount={currentCloudOptIn.length}
          chatLocale={chatLocale}
          onStartRename={() => {
            if (!currentRoom) return;
            setDraftRoomTitle(currentRoom.title || currentRoom.id);
            setEditingRoomTitle(true);
          }}
          onDraftTitleChange={setDraftRoomTitle}
          onSaveRename={() => void handleSaveRename()}
          onCancelRename={() => {
            setEditingRoomTitle(false);
            setDraftRoomTitle(currentRoom?.title || selectedRoomId);
          }}
          onCopyRoomId={(id) => void handleCopyRoomId(id)}
          onToggleArchive={(room) => void handleToggleArchive(room)}
          onRequestDelete={(room) => setDeleteTargetRoom(room)}
          onMemberChange={handleMemberChange}
          onToggleSearch={() => setSearchOpen((prev) => !prev)}
          onToggleInspector={() => setInspectorOpen((prev) => !prev)}
          onScheduleFromRoom={currentRoom ? () => setScheduleOpen(true) : undefined}
          scheduleActionLabel={scheduleMessages[resolvedLocale].fromRoom}
        />

        <RoomTimeline
          timelineRef={timelineRef}
          selectedRoomId={selectedRoomId}
          currentRoom={currentRoom}
          roomMessages={roomMessages}
          activeStreams={activeStreams}
          deliveriesByMessage={deliveriesByMessage}
          recentWorkRecords={recentWorkRecords}
          roomApprovalAlerts={roomApprovalAlerts}
          peers={peers}
          peerAvatars={peerAvatars}
          goalDetail={goalDetail}
          onOpenGoal={onOpenGoal}
          searchOpen={searchOpen}
          searchQuery={searchQuery}
          searchScope={searchScope}
          searching={searching}
          searchHits={searchHits}
          searchError={searchError}
          lastSearchedQuery={lastSearchedQuery}
          onSearchQueryChange={setSearchQuery}
          onSearchScopeChange={setSearchScope}
          onSearchSubmit={handleSearchMessages}
          onClearSearch={() => {
            setSearchHits(null);
            setSearchQuery("");
            setLastSearchedQuery("");
          }}
          onSelectSearchHit={(roomId) => {
            onSelectRoom(roomId);
            setSearchHits(null);
          }}
          canReply={Boolean(onSendRoomMessage && currentRoom)}
          replyLabel={replyLabel}
          busyDeliveries={busyDeliveries}
          highlightedMessageId={highlightedMessageId}
          onReply={setReplyTo}
          onCopySession={(id) => void handleCopySession(id)}
          onCopyMessage={(content) => void handleCopyMessage(content)}
          onOpenInApp={(peerId, sid) => void handleOpenInApp(peerId, sid)}
          onCancelDelivery={onCancelDelivery}
          onRetryDelivery={onRetryDelivery}
          onDeliveryAction={(id, fn) => void handleDeliveryAction(id, fn)}
          onJumpToMessage={handleJumpToMessage}
          onScroll={handleTimelineScroll}
          onWheel={handleTimelineWheel}
        />

        <div className="room-chat-overlay">
          {showScrollToBottom && (roomMessages.length > 0 || activeStreams.length > 0) && (
            <button
              type="button"
              className="timeline-scroll-bottom-btn rooms-scroll-btn"
              onClick={() => scrollToBottom("smooth")}
            >
              <ArrowDown size={13} />
              <span>{t.rooms.scrollToBottom}</span>
              {pendingNewCount > 0 && (
                <span className="rooms-new-pill">
                  {fmt(t.rooms.newMessagesCount, { count: pendingNewCount })}
                </span>
              )}
            </button>
          )}

          {(toastMessage || scheduleToast) && (
            <div className="rooms-toast" role="status">
              <span>{scheduleToast?.text ?? toastMessage}</span>
              {scheduleToast && onOpenSchedule && (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    onOpenSchedule(scheduleToast.scheduleId);
                    setScheduleToast(null);
                  }}
                >
                  {scheduleMessages[resolvedLocale].viewSchedules}
                </button>
              )}
            </div>
          )}
        </div>

        {currentRoom && onSendRoomMessage && (
          <>
            {activeRoomDeliveriesCount > 0 && (
              <div className="rooms-queue-bar" role="status">
                <span className="rooms-queue-bar-left">
                  <Loader2 size={12} className="spin" aria-hidden="true" />
                  <span>{t.rooms.queuedDeliveriesBar}</span>
                </span>
                <span className="mono">
                  {fmt(t.rooms.queuedDeliveriesCount, { count: activeRoomDeliveriesCount })}
                </span>
              </div>
            )}
            <div className="room-chat-composer rooms-composer-dock">
              <RoomComposer
                key={currentRoom.id}
                room={currentRoom}
                peers={peers}
                sessions={sessions}
                locale={chatLocale}
                replyTo={replyTo}
                onCancelReply={() => {
                  if (visit.active) setReplyTo((current) => (current === replyTo ? null : current));
                }}
                onSend={async (payload) => {
                  await onSendRoomMessage(
                    currentRoom.id,
                    mapComposerSendPayload(currentRoom.id, payload),
                  );
                }}
                onCreateWorktree={
                  onCreateWorktree
                    ? async (payload) =>
                        onCreateWorktree(
                          mapCreateWorktreePayload(
                            currentRoom.id,
                            currentRoom.default_cwd,
                            payload,
                            chatLocale,
                          ),
                        )
                    : undefined
                }
              />
            </div>
          </>
        )}
      </section>

      {inspectorVisible && (
        <div
          className="rooms-inspector-backdrop"
          aria-hidden="true"
          onClick={() => setInspectorOpen(false)}
        />
      )}
      {currentRoom && inspectorOpen && (
        <RoomInspector
          currentRoom={currentRoom}
          peers={peers}
          peerAvatars={peerAvatars}
          messageCount={roomMessages.length}
          activeDeliveryCount={activeRoomDeliveriesCount}
          roomActionBusy={roomActionBusy}
          copiedRoomId={copiedRoomId}
          cloudPullPeers={cloudPullPeers}
          currentCloudOptIn={currentCloudOptIn}
          orphanCloudOptInIds={orphanCloudOptInIds}
          showCloudOptInSection={showCloudOptInSection}
          goalDetail={goalDetail}
          onClose={() => setInspectorOpen(false)}
          onCopyRoomId={(id) => void handleCopyRoomId(id)}
          onMemberChange={handleMemberChange}
          onToggleCloudOptIn={(peerId, enabled) => void handleToggleCloudOptIn(peerId, enabled)}
          onToggleArchive={(room) => void handleToggleArchive(room)}
          onRequestDelete={(room) => setDeleteTargetRoom(room)}
          onOpenGoal={onOpenGoal}
        />
      )}

      {onCreateRoom && newRoomOpen && (
        <NewRoomDialog
          open={newRoomOpen}
          onOpenChange={setNewRoomOpen}
          peers={peers}
          sessions={sessions}
          locale={chatLocale}
          onCreateRoom={async (payload) => {
            const created = await onCreateRoom(payload);
            if (!created || !visit.active) return;
            const id = typeof created === "string" ? created : created.id;
            if (id) onSelectRoom(id);
          }}
        />
      )}

      {currentRoom && scheduleOpen && (
        <ScheduleDialog
          prefill={buildRoomSchedulePrefill(currentRoom)}
          peers={peers}
          sessions={sessions}
          rooms={rooms}
          onClose={() => setScheduleOpen(false)}
          onCreateSchedule={async (body: CreateScheduleRequest) => {
            const task = await (onCreateSchedule ?? api.createSchedule)(body);
            if (!visit.active) return task;
            setScheduleOpen(false);
            const labels = scheduleMessages[resolvedLocale];
            setScheduleToast({
              text: labels.createdFromRoom,
              scheduleId: task?.id,
            });
            return task;
          }}
          onUpdateSchedule={async () => {}}
        />
      )}

      <ConfirmDialog
        open={deleteTargetRoom !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTargetRoom(null);
        }}
        title={t.rooms.deleteRoomTitle}
        description={
          deleteTargetRoom
            ? fmt(t.rooms.deleteRoomConfirm, {
                title: deleteTargetRoom.title || deleteTargetRoom.id,
              })
            : ""
        }
        confirmLabel={t.rooms.deleteRoom}
        cancelLabel={t.rooms.cancel}
        destructive
        busy={!!deleteTargetRoom && busyRooms.has(deleteTargetRoom.id)}
        onConfirm={handleConfirmDeleteRoom}
      />
    </div>
  );
};
