import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  ArrowDown,
  CalendarClock,
  Check,
  Cloud,
  Copy,
  ExternalLink,
  Pencil,
  Plus,
  RotateCcw,
  Search,
  Sparkles,
  Target,
  Trash2,
  X,
} from "lucide-react";
import { api, formatTimestamp } from "../api";
import {
  NewRoomDialog,
  RoomComposer,
  getComposerMessages,
  type ComposerLocale,
  type ComposerSendPayload,
  type CreateRoomPayload,
  type CreateWorktreePayload,
  type CreateWorktreeResult,
} from "../features/rooms/composer";
import { orderedRoomMessages } from "../features/rooms/stream/view";
import { buildRoomSchedulePrefill } from "../features/rooms/schedulePrefill";
import { groupDeliveries } from "../features/rooms/timeline/view/DeliveryGroup";
import { createDeliveryLock } from "../features/rooms/timeline/model";
import { roomMessages as timelineLabels } from "../features/rooms/timeline/view/messages";
import { copyToClipboard, openSession } from "../features/rooms/timeline/view/session";
import {
  getHarnessMeta,
  getHarnessShortLabel,
  resolvePeerHarnessKind,
} from "../harnesses";
import { SelectDropdown } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { WorkRecordPanel } from "./WorkRecordPanel";
import { ConfirmDialog } from "./ui/AlertDialog";
import { Badge } from "./ui";
import { UiSwitch } from "./ui/Switch";
import { UiTooltip } from "./ui/Tooltip";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { ScheduleDialog } from "../features/schedules/ScheduleDialog";
import { scheduleMessages } from "../features/schedules/messages";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  CreateScheduleRequest,
  DeliveryRecord,
  DeliveryStatus,
  GoalDetail,
  LiveStreamState,
  MessageSearchHit,
  PeerStatusSummary,
  Room,
  SessionRef,
  ScheduledTask,
  UpdateRoomRequest,
  WorkRecordStep,
} from "../types";

type ChatRoom = Room & {
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
  peer_sessions?: Record<string, string>;
};

type ChatUpdateRoomRequest = UpdateRoomRequest & {
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
};

type ChatSendRoomMessageRequest = {
  from_peer?: string;
  room_id?: string;
  targets: Array<{ peer_id: string; session_strategy: unknown }>;
  content: string;
  reply_to?: string;
};

type ChatCreateWorktreeRequest = {
  repo_root: string;
  name: string;
  branch?: string;
  room_id?: string;
};

export function nextRoomMembers(members: readonly string[], peerId: string, action: "add" | "remove") {
  if (action === "add") {
    if (!peerId || peerId.toLowerCase() === "human" || members.includes(peerId)) return;
    return [...members, peerId];
  }
  const next = members.filter(id => id !== peerId);
  if (next.length && next.length < members.length) return next;
}

export function findReplyQuote(roomMessages: readonly ChatMessage[], msg: ChatMessage) {
  if (!msg.reply_to || msg.reply_to === msg.id) return;
  for (const candidate of roomMessages) {
    if (candidate.room_id !== msg.room_id) continue;
    if (candidate.id === msg.id) break;
    if (candidate.id !== msg.reply_to || candidate.created_at > msg.created_at) continue;
    const text = candidate.content.replace(/\s+/g, " ").trim();
    return {
      from_peer: candidate.from_peer,
      snippet: text.length > 160 ? text.slice(0, 157).trimEnd() + "…" : text,
    };
  }
}

export function mapComposerSendPayload(
  roomId: string,
  payload: ComposerSendPayload,
): ChatSendRoomMessageRequest {
  return {
    from_peer: "human",
    room_id: roomId,
    targets: payload.targets,
    content: payload.content,
    ...(payload.reply_to ? { reply_to: payload.reply_to } : {}),
  };
}

export function mapCreateWorktreePayload(
  roomId: string,
  defaultCwd: string | null | undefined,
  payload: CreateWorktreePayload,
  locale: ComposerLocale = "en",
): ChatCreateWorktreeRequest {
  const repoRoot = (payload.repo_root || payload.cwd || defaultCwd || "").trim();
  if (!repoRoot) {
    throw new Error(locale === "zh"
      ? "请先填写仓库根目录或工作区路径。"
      : "Specify a repository root or workspace path before creating a worktree.");
  }
  return {
    repo_root: repoRoot,
    name: payload.name,
    ...(payload.branch ? { branch: payload.branch } : {}),
    room_id: roomId,
  };
}

export interface RoomsViewProps {
  rooms: ChatRoom[];
  selectedRoomId: string;
  onSelectRoom: (roomId: string) => void;
  onCreateRoom?: (req: CreateRoomPayload) => Promise<void | string | Pick<Room, "id">>;
  messages: ChatMessage[];
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  liveStreams: Record<string, LiveStreamState>;
  recentWorkRecords: Record<string, WorkRecordStep[]>;
  approvalAlerts: ApprovalBlockedPayload[];
  paused: boolean;
  onUpdateRoom: (id: string, body: ChatUpdateRoomRequest) => Promise<void>;
  onSendRoomMessage?: (roomId: string, body: ChatSendRoomMessageRequest) => Promise<unknown>;
  onCreateWorktree?: (req: ChatCreateWorktreeRequest) => Promise<CreateWorktreeResult | void>;
  onDeleteRoom: (id: string) => Promise<void>;
  onCancelDelivery?: (id: string) => Promise<void>;
  onRetryDelivery?: (id: string) => Promise<void>;
  /** Share the UI lock with the queue across route changes. Acquire it only once per action. */
  deliveryLock?: ReturnType<typeof createDeliveryLock>;
  peerAvatars?: Record<string, string>;
  goalDetail?: GoalDetail | null;
  onOpenGoal?: (goalId: string) => void;
  onCreateSchedule?: (body: CreateScheduleRequest) => Promise<ScheduledTask | void>;
  onOpenSchedule?: (scheduleId?: string) => void;
}

const CANCELLABLE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
]);

const RETRYABLE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "failed",
  "cancelled",
]);

const DELIVERY_TONE: Record<DeliveryStatus, string> = {
  queued: "slate",
  waiting_idle: "amber",
  debouncing: "blue",
  dispatched: "accent",
  remote_waiting: "amber",
  delivered: "green",
  failed: "red",
  cancelled: "slate",
};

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
  const chat = getComposerMessages(chatLocale);
  const [newRoomOpen, setNewRoomOpen] = useState(false);
  const [replyTo, setReplyTo] = useState<ChatMessage | null>(null);
  const [roomChatError, setRoomChatError] = useState<string | null>(null);
  const [showArchived, setShowArchived] = useState(false);

  const [editingRoomTitle, setEditingRoomTitle] = useState(false);
  const [draftRoomTitle, setDraftRoomTitle] = useState("");
  const [roomActions] = useState(createDeliveryLock);
  const busyRooms = useSyncExternalStore(roomActions.subscribe, roomActions.getSnapshot, roomActions.getSnapshot);
  const roomActionBusy = busyRooms.has(selectedRoomId);
  const [deleteTargetRoom, setDeleteTargetRoom] = useState<Room | null>(null);
  const [copiedRoomId, setCopiedRoomId] = useState<string | null>(null);
  const [scheduleOpen, setScheduleOpen] = useState(false);

  const [searchQuery, setSearchQuery] = useState("");
  const [searchScope, setSearchScope] = useState<"all" | "current">("all");
  const [searching, setSearching] = useState(false);
  const [searchHits, setSearchHits] = useState<MessageSearchHit[] | null>(null);
  const [lastSearchedQuery, setLastSearchedQuery] = useState("");
  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const [toastAction, setToastAction] = useState<{ label: string; run: () => void } | null>(null);
  const [localLock] = useState(createDeliveryLock);
  const deliveryLock = sharedLock ?? localLock;
  const busyDeliveries = useSyncExternalStore(
    deliveryLock.subscribe, deliveryLock.getSnapshot, deliveryLock.getSnapshot,
  );
  const [showScrollToBottom, setShowScrollToBottom] = useState(false);
  const [cloudOptInOverrides, setCloudOptInOverrides] = useState(new Map<string, string[]>());

  const timelineRef = useRef<HTMLDivElement | null>(null);
  const stickyBottomRef = useRef(true);
  const lastScrollTopRef = useRef(0);
  const smoothScrollingRef = useRef(false);
  const lastRoomIdRef = useRef(selectedRoomId);
  const toastTimerRef = useRef<number | null>(null);
  const copiedRoomTimerRef = useRef<number | null>(null);
  const searchRequest = useRef<AbortController | null>(null);
  const [searchError, setSearchError] = useState("");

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

  // The same ID after A -> B -> A is a different visit. Late callbacks must
  // not navigate, finish a new edit or install a timer in the new visit.
  const visit = useMemo(() => ({ active: false }), [selectedRoomId]);
  const latest = useRef({ rooms, showArchived });
  useLayoutEffect(() => { latest.current = { rooms, showArchived }; }, [rooms, showArchived]);
  useLayoutEffect(() => {
    visit.active = true;
    setToastMessage(null);
    setToastAction(null);
    setCopiedRoomId(null);
    setDeleteTargetRoom(null);
    return () => {
      visit.active = false;
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      if (copiedRoomTimerRef.current !== null) {
        window.clearTimeout(copiedRoomTimerRef.current);
      }
    };
  }, [visit]);

  const showToast = (msg: string, action?: { label: string; run: () => void }) => {
    if (!visit.active) return;
    setToastMessage(msg);
    setToastAction(action ?? null);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToastMessage(null);
      setToastAction(null);
      toastTimerRef.current = null;
    }, 3200);
  };

  const currentRoom = useMemo(
    () => rooms.find((r) => r.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId]
  );
  const members = currentRoom?.members ?? [];
  const availablePeers = peers.filter(peer =>
    peer.id.trim() && peer.id.trim().toLowerCase() !== "human" && !members.includes(peer.id)
  );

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
    [rooms]
  );

  const cloudPullPeers = useMemo(
    () =>
      peers.filter(
        (p) => p.endpoint.kind === "cloud_pull" || p.harness_kind === "cloud"
      ),
    [peers]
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
        (id) => !cloudPullPeers.some((p) => p.id === id)
      ),
    [currentCloudOptIn, cloudPullPeers]
  );

  const sortedRooms = useMemo(() => {
    const visible = showArchived ? rooms : rooms.filter((r) => !r.archived);
    return [...visible].sort((a, b) => b.updated_at - a.updated_at);
  }, [rooms, showArchived]);

  const roomMessages = useMemo(
    () => orderedRoomMessages(selectedRoomId, messages),
    [messages, selectedRoomId]
  );

  const deliveriesByMessage = useMemo(
    () => groupDeliveries(selectedRoomId, deliveries),
    [deliveries, selectedRoomId]
  );

  const activeStreams = useMemo(
    () =>
      Object.values(liveStreams).filter(
        (s) =>
          s.room_id === selectedRoomId &&
          (s.text.length > 0 || s.steps.length > 0)
      ),
    [liveStreams, selectedRoomId]
  );

  const roomApprovalAlerts = useMemo(
    () => approvalAlerts.filter((a) => a.room_id === selectedRoomId),
    [approvalAlerts, selectedRoomId]
  );

  const streamScrollSignature = useMemo(
    () =>
      activeStreams
        .map(
          (s) =>
            `${s.key}:${s.text.length}:${s.steps
              .map(
                (st) =>
                  `${st.kind}:${st.text?.length ?? 0}:${st.tool_input?.length ?? 0}:${st.tool_output?.length ?? 0}`
              )
              .join(",")}`
        )
        .join("|"),
    [activeStreams]
  );

  const scrollToBottom = useCallback((behavior: ScrollBehavior = "auto") => {
    const el = timelineRef.current;
    if (!el) return;
    stickyBottomRef.current = true;
    setShowScrollToBottom((prev) => (prev ? false : prev));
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
      if (!el || el.scrollHeight - el.clientHeight <= 48) {
        return;
      }
      const target = e.target as HTMLElement | null;
      const innerPre = target?.closest(".work-step-thinking-text, .work-step-code") as HTMLElement | null;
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
      stickyBottomRef.current = true;
      smoothScrollingRef.current = false;
    }
    if (!stickyBottomRef.current) return;
    const el = timelineRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    lastScrollTopRef.current = el.scrollTop;
    setShowScrollToBottom((prev) => (prev ? false : prev));
  }, [roomMessages, deliveriesByMessage, streamScrollSignature, selectedRoomId]);

  const resolveAvatarUrl = (peerId: string, kind?: ReturnType<typeof resolvePeerHarnessKind> | null) => {
    if (!peerAvatars) return undefined;
    if (peerAvatars[peerId]) return peerAvatars[peerId];
    if (kind) {
      const defaultId = getHarnessMeta(kind).defaultPeerId;
      if (peerAvatars[defaultId]) return peerAvatars[defaultId];
    }
    return undefined;
  };

  const handleCopySession = async (sessionId: string) => {
    const ok = await copyToClipboard(sessionId);
    if (ok) {
      showToast(t.rooms.copiedSessionToast);
    }
  };

  const handleCopyRoomId = async (roomId: string) => {
    const ok = await copyToClipboard(roomId);
    if (ok && visit.active) {
      setCopiedRoomId(roomId);
      if (copiedRoomTimerRef.current !== null) {
        window.clearTimeout(copiedRoomTimerRef.current);
      }
      copiedRoomTimerRef.current = window.setTimeout(() => {
        setCopiedRoomId(null);
        copiedRoomTimerRef.current = null;
      }, 1800);
      showToast(t.rooms.copiedRoomIdToast);
    }
  };

  const handleOpenInApp = async (peerId: string, sessionId?: string | null) => {
    showToast(await openSession(
      peerId, sessionId, peers, sessions, t.rooms, timelineLabels[resolvedLocale].copyFailed,
    ));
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
      showToast(error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed);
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
    const next = nextRoomMembers(members, peerId, action);
    if (!next) return;
    setRoomChatError(null);
    void runRoomAction(
      currentRoom.id,
      () => onUpdateRoom(currentRoom.id, { members: next }),
      error => setRoomChatError(error instanceof Error ? error.message : String(error)),
    );
  };

  const handleToggleCloudOptIn = async (peerId: string, enabled: boolean) => {
    if (!currentRoom || roomActionBusy) return;
    const roomId = currentRoom.id;
    const base = currentCloudOptIn;
    const next = enabled
      ? Array.from(new Set([...base, peerId]))
      : base.filter((id) => id !== peerId);
    await runRoomAction(roomId, async () => {
      setCloudOptInOverrides(prev => new Map(prev).set(roomId, next));
      try {
        await onUpdateRoom(roomId, { cloud_opt_in_peers: next });
        showToast(t.rooms.cloudOptInSavedToast);
      } catch (err) {
        showToast(fmt(t.rooms.cloudOptInFailedToast, {
          error: err instanceof Error ? err.message : String(err),
        }));
      } finally {
        // Reveal the latest server value even if it changed during the write.
        setCloudOptInOverrides(prev => {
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
      if (visit.active && nextArchived && !latest.current.showArchived && targetRoom.id === selectedRoomId) {
        const nextActive = latest.current.rooms.find(
          (r) => !r.archived && r.id !== targetRoom.id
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
        50, { signal: request.signal }
      );
      if (request.signal.aborted) return;
      setSearchHits(hits);
      setLastSearchedQuery(q);
    } catch (error) {
      if (!request.signal.aborted) {
        setSearchError(error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed);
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
    fn?: (deliveryId: string) => Promise<void>
  ) => {
    if (!fn) return;
    try {
      await deliveryLock.run(id, fn);
    } catch (error) {
      showToast(error instanceof Error ? error.message : timelineLabels[resolvedLocale].actionFailed);
    }
  };

  const handleCreateRoomSchedule = async (body: CreateScheduleRequest) => {
    const task = await (onCreateSchedule ?? api.createSchedule)(body);
    if (!visit.active) return task;
    setScheduleOpen(false);
    const labels = scheduleMessages[resolvedLocale];
    showToast(labels.createdFromRoom, onOpenSchedule ? {
      label: labels.viewSchedules,
      run: () => onOpenSchedule(task?.id),
    } : undefined);
    return task;
  };

  return (
    <div className="split-view">
      {/* Room Sidebar */}
      <aside className="list-pane">
        <div className="pane-header">
          <span>{fmt(t.rooms.roomsHeading, { count: sortedRooms.length })}</span>
          {onCreateRoom && (
            <button
              type="button"
              className="btn btn-sm btn-primary"
              title={chat.newRoom}
              onClick={() => setNewRoomOpen(true)}
            >
              <Plus size={13} aria-hidden="true" />
              {chatLocale === "zh" ? "新建聊天" : "New Chat"}
            </button>
          )}
        </div>
        <div
          style={{
            padding: "6px 12px",
            borderBottom: "1px solid var(--border-subtle)",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            fontSize: "var(--text-xs)",
            color: "var(--text-muted)",
          }}
        >
          <label style={{ display: "flex", alignItems: "center", gap: 8, cursor: "pointer" }}>
            <UiSwitch
              size="sm"
              ariaLabel={t.rooms.showArchived}
              checked={showArchived}
              onCheckedChange={(checked) => {
                setShowArchived(checked);
                if (!checked && currentRoom?.archived) {
                  const nextActive = rooms.find((r) => !r.archived);
                  onSelectRoom(nextActive?.id ?? "");
                }
              }}
            />
            {archivedCount > 0
              ? fmt(t.rooms.showArchivedCount, { count: archivedCount })
              : t.rooms.showArchived}
          </label>
        </div>
        <div className="scroll-list">
          {rooms.length === 0 ? (
            <div className="empty-state" style={{ padding: "24px 12px", fontSize: "var(--text-xs)" }}>
              {t.rooms.emptyTitle}
            </div>
          ) : sortedRooms.length === 0 ? (
            <div className="empty-state" style={{ padding: "24px 12px", fontSize: "var(--text-xs)" }}>
              {!showArchived && archivedCount > 0
                ? t.rooms.noActiveRooms
                : t.rooms.emptyFilteredRooms}
            </div>
          ) : (
            sortedRooms.map((room) => (
              <div key={room.id} className="room-list-item">
                <button
                  type="button"
                  aria-current={selectedRoomId === room.id || undefined}
                  className={`list-row ${selectedRoomId === room.id ? "active" : ""}`}
                  onClick={() => onSelectRoom(room.id)}
                >
                  <span className="list-row-top">
                    <span className="list-row-title">{room.title || room.id}</span>
                    {!!room.cloud_opt_in_peers?.length && (
                      <Badge tone="warning">
                        {fmt(t.rooms.cloudOptInBadge, { count: room.cloud_opt_in_peers.length })}
                      </Badge>
                    )}
                    {room.archived && <span className="pill slate">{t.rooms.archivedBadge}</span>}
                  </span>
                  <span className="list-row-sub">
                    <span className="mono" title={room.id}>{room.id}</span>
                    <span>{formatTimestamp(room.updated_at, resolvedLocale)}</span>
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
                        void handleToggleArchive(room);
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
                        setDeleteTargetRoom(room);
                      }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </UiTooltip>
                </div>
              </div>
            ))
          )}
        </div>
      </aside>

      {/* Active Room Timeline */}
      <section className="chat-pane">
        <div className="chat-header" style={{ gap: 12, flexWrap: "wrap" }}>
          <div style={{ minWidth: 0, flex: "1 1 180px" }}>
            {editingRoomTitle ? (
              <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <input
                  type="text"
                  className="input"
                  style={{ height: 28, padding: "3px 8px", fontSize: "var(--text-base)", flex: 1, maxWidth: 280 }}
                  value={draftRoomTitle}
                  disabled={roomActionBusy}
                  autoFocus
                  onChange={(e) => setDraftRoomTitle(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void handleSaveRename();
                    } else if (e.key === "Escape") {
                      setEditingRoomTitle(false);
                      setDraftRoomTitle(currentRoom?.title || selectedRoomId);
                    }
                  }}
                />
                <button
                  type="button"
                  className="btn btn-sm btn-primary"
                  disabled={roomActionBusy || !draftRoomTitle.trim()}
                  onClick={() => void handleSaveRename()}
                >
                  <Check size={12} />
                  {t.rooms.renameSave}
                </button>
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setEditingRoomTitle(false);
                    setDraftRoomTitle(currentRoom?.title || selectedRoomId);
                  }}
                >
                  <X size={12} />
                  {t.rooms.renameCancel}
                </button>
              </div>
            ) : (
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap", minWidth: 0 }}>
                <span style={{ fontWeight: 650, fontSize: "var(--text-md)", overflowWrap: "anywhere" }}>
                  {currentRoom
                    ? currentRoom.title ||
                      fmt(t.rooms.roomFallbackTitle, { id: selectedRoomId })
                    : selectedRoomId
                      ? fmt(t.rooms.roomFallbackTitle, { id: selectedRoomId })
                      : t.app.tabs.rooms.title}
                </span>
                {currentRoom?.archived && (
                  <span className="pill slate">{t.rooms.archivedBadge}</span>
                )}
                {currentRoom && (
                  <UiTooltip content={t.rooms.renameTitle}>
                    <button
                      type="button"
                      className="btn btn-sm"
                      style={{ padding: "2px 6px" }}
                      aria-label={t.rooms.renameTitle}
                      onClick={() => {
                        setDraftRoomTitle(currentRoom.title || currentRoom.id);
                        setEditingRoomTitle(true);
                      }}
                    >
                      <Pencil size={12} />
                    </button>
                  </UiTooltip>
                )}
              </div>
            )}
            {selectedRoomId && (
              <div className="chat-meta-row">
                <UiTooltip content={t.rooms.copyRoomIdTooltip} side="bottom">
                  <button
                    type="button"
                    className={`room-id-copy-btn ${copiedRoomId === selectedRoomId ? "copied" : ""}`}
                    onClick={() => void handleCopyRoomId(selectedRoomId)}
                  >
                    <span className="room-id-copy-label">room_id:</span>
                    <span className="room-id-copy-value">{selectedRoomId}</span>
                    {copiedRoomId === selectedRoomId ? (
                      <Check size={11} className="room-id-copy-icon" />
                    ) : (
                      <Copy size={11} className="room-id-copy-icon" />
                    )}
                  </button>
                </UiTooltip>
                <span className="chat-meta-sep" aria-hidden="true">·</span>
                <span className="mono chat-meta-count">
                  {fmt(
                    roomMessages.length === 1
                      ? t.rooms.messageCountSingular
                      : t.rooms.messageCount,
                    { count: roomMessages.length }
                  )}
                </span>
              </div>
            )}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
            {paused && (
              <span className="pill red">{t.rooms.killSwitchPill}</span>
            )}
            {currentRoom && (
              <>
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => setScheduleOpen(true)}
                >
                  <CalendarClock size={12} aria-hidden="true" />
                  {scheduleMessages[resolvedLocale].fromRoom}
                </button>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={roomActionBusy}
                  onClick={() => void handleToggleArchive(currentRoom)}
                >
                  {currentRoom.archived ? (
                    <ArchiveRestore size={12} />
                  ) : (
                    <Archive size={12} />
                  )}
                  {currentRoom.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                </button>
                <button
                  type="button"
                  className="btn btn-danger btn-sm"
                  disabled={roomActionBusy}
                  onClick={() => setDeleteTargetRoom(currentRoom)}
                >
                  <Trash2 size={12} />
                  {t.rooms.deleteRoom}
                </button>
              </>
            )}
          </div>

          {currentRoom && (
            <div className="room-chat-members" role="group" aria-label={chat.peers}>
              {members.map(peerId => {
                const peer = peers.find(p => p.id === peerId);
                const name = peer?.display_name?.trim() || peerId;
                const kind = resolvePeerHarnessKind(peerId, peers);
                return (
                  <span key={peerId} className="pill slate" title={peerId}>
                    <PeerAvatar peerId={peerId} harnessKind={kind} avatarUrl={resolveAvatarUrl(peerId, kind)} size={16} />
                    <span className="room-chat-label">{name}</span>
                    <button
                      type="button"
                      className="room-row-action-btn room-chat-remove"
                      aria-label={chatLocale === "zh" ? `移除 ${name}` : `Remove ${name}`}
                      disabled={members.length <= 1 || roomActionBusy}
                      onClick={() => handleMemberChange(peerId, "remove")}
                    >
                      <X size={12} aria-hidden="true" />
                    </button>
                  </span>
                );
              })}
              {availablePeers.length > 0 && (
                <SelectDropdown
                  size="sm"
                  className="room-chat-label"
                  ariaLabel={chatLocale === "zh" ? "添加成员" : "Add peer"}
                  placeholder={`+ ${chat.peers}`}
                  value=""
                  disabled={roomActionBusy}
                  onChange={peerId => handleMemberChange(peerId, "add")}
                  options={availablePeers.map(peer => ({
                    value: peer.id,
                    label: peer.display_name || peer.id,
                  }))}
                />
              )}
              {currentRoom.worktree_id && (
                <span className="pill accent" title={currentRoom.worktree_id}>
                  Worktree <span className="room-chat-label">{currentRoom.worktree_id}</span>
                </span>
              )}
              {currentRoom.default_cwd && (
                <span className="pill slate mono" title={`${chat.cwd} · ${currentRoom.default_cwd}`}>
                  <span className="room-chat-label">{currentRoom.default_cwd}</span>
                </span>
              )}
              {roomChatError && (
                <span className="room-chat-error" role="alert">{roomChatError}</span>
              )}
            </div>
          )}
        </div>

        {/* Per-Room CloudPull Opt-In Bar */}
        {showCloudOptInSection && currentRoom && (
          <div
            style={{
              display: "flex",
              flexDirection: "column",
              gap: 6,
              padding: "8px 18px",
              background: "var(--amber-soft)",
              borderBottom: "1px solid var(--border-subtle)",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
              <Cloud size={13} />
              <span style={{ fontWeight: 650, fontSize: "var(--text-sm)" }}>
                {t.rooms.cloudOptInTitle}
              </span>
              <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                room_id: {currentRoom.id}
              </span>
            </div>
            <div
              style={{
                display: "flex",
                alignItems: "center",
                gap: 6,
                fontSize: "var(--text-xs)",
                color: "var(--text-secondary)",
              }}
            >
              <AlertTriangle size={12} />
              <span>{t.rooms.cloudOptInWarning}</span>
            </div>
            <div style={{ display: "flex", alignItems: "center", gap: 12, flexWrap: "wrap" }}>
              {cloudPullPeers.map((peer) => {
                const checked = currentCloudOptIn.includes(peer.id);
                const switchId = `room-cloud-optin-${currentRoom.id}-${peer.id}`;
                return (
                  <div
                    key={peer.id}
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                  >
                    <label
                      htmlFor={switchId}
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 6,
                        cursor: "pointer",
                        fontSize: "var(--text-sm)",
                      }}
                    >
                      <PeerAvatar
                        peerId={peer.id}
                        harnessKind="cloud"
                        size={18}
                      />
                      <span style={{ fontWeight: 600 }}>
                        {peer.display_name || peer.id}
                      </span>
                      <span className="mono" style={{ color: "var(--text-muted)" }}>
                        @{peer.id}
                      </span>
                    </label>
                    <UiSwitch
                      id={switchId}
                      checked={checked}
                      disabled={roomActionBusy}
                      onCheckedChange={(next) =>
                        void handleToggleCloudOptIn(peer.id, next)
                      }
                      ariaLabel={fmt(t.rooms.cloudOptInToggleAria, {
                        peer: peer.id,
                      })}
                    />
                  </div>
                );
              })}
              {orphanCloudOptInIds.map((peerId) => {
                const switchId = `room-cloud-optin-${currentRoom.id}-${peerId}`;
                return (
                  <div
                    key={peerId}
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                  >
                    <label
                      htmlFor={switchId}
                      className="mono"
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 6,
                        cursor: "pointer",
                        fontSize: "var(--text-sm)",
                      }}
                    >
                      <span style={{ fontWeight: 600 }}>@{peerId}</span>
                    </label>
                    <UiSwitch
                      id={switchId}
                      checked
                      disabled={roomActionBusy}
                      onCheckedChange={(next) =>
                        void handleToggleCloudOptIn(peerId, next)
                      }
                      ariaLabel={fmt(t.rooms.cloudOptInToggleAria, {
                        peer: peerId,
                      })}
                    />
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {/* Room Message Search Bar */}
        <form
          onSubmit={handleSearchMessages}
          style={{
            display: "flex",
            alignItems: "center",
            gap: 8,
            padding: "8px 18px",
            background: "var(--bg-elevated)",
            borderBottom: "1px solid var(--border-subtle)",
            flexWrap: "wrap",
          }}
        >
          <div style={{ position: "relative", flex: "1 1 160px", minWidth: 0 }}>
            <Search
              size={13}
              style={{
                position: "absolute",
                left: 9,
                top: "50%",
                transform: "translateY(-50%)",
                color: "var(--text-muted)",
                pointerEvents: "none",
              }}
            />
            <input
              type="text"
              className="input"
              style={{ width: "100%", height: 28, padding: "4px 10px 4px 28px", fontSize: "var(--text-sm)" }}
              placeholder={t.rooms.searchPlaceholder}
              aria-label={t.rooms.searchPlaceholder}
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
          </div>
          <SelectDropdown
            size="sm"
            ariaLabel={timelineLabels[resolvedLocale].scope}
            value={searchScope}
            options={
              selectedRoomId
                ? [
                    { value: "all", label: t.rooms.searchAllRooms },
                    { value: "current", label: t.rooms.searchCurrentRoom },
                  ]
                : [{ value: "all", label: t.rooms.searchAllRooms }]
            }
            onChange={(val) => setSearchScope(val as "all" | "current")}
            minWidth={112}
          />
          <button
            type="submit"
            className="btn btn-sm"
            disabled={searching || !searchQuery.trim()}
          >
            {t.rooms.searchBtn}
          </button>
          {searchHits !== null && (
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => {
                setSearchHits(null);
                setSearchQuery("");
                setLastSearchedQuery("");
              }}
            >
              <X size={12} />
              {t.rooms.clearSearch}
            </button>
          )}
        </form>

        {goalDetail && currentRoom?.goal_id === goalDetail.goal.id && (
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 10,
              padding: "7px 18px",
              background: "var(--accent-soft)",
              borderBottom: "1px solid var(--border-subtle)",
              fontSize: "var(--text-xs)",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
              <Target size={13} />
              <span style={{ fontWeight: 600 }}>
                {goalDetail.goal.title}
              </span>
              <span className="pill slate">
                {t.goals.statuses[goalDetail.goal.status] ?? goalDetail.goal.status}
              </span>
              <span style={{ color: "var(--text-secondary)" }}>
                {fmt(t.goals.roomBannerProgress, {
                  done: goalDetail.tasks.filter((tk) => tk.status === "done").length,
                  total: goalDetail.tasks.length,
                })}
              </span>
              {goalDetail.tasks.some((tk) => tk.projection) && (
                <span className="pill amber mono">
                  {goalDetail.tasks
                    .filter((tk) => tk.projection)
                    .map((tk) => tk.projection?.projection_id)
                    .filter(Boolean)
                    .slice(0, 2)
                    .join(", ")}
                </span>
              )}
            </div>
            {onOpenGoal && (
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => onOpenGoal(goalDetail.goal.id)}
              >
                {t.goals.roomBannerViewGoal}
              </button>
            )}
          </div>
        )}

        {searchError && <div className="ui-error" role="alert">
          {searchError} {searchHits && timelineLabels[resolvedLocale].stale}
        </div>}
        {searchHits !== null && (
          <div
            style={{
              maxHeight: 220,
              overflowY: "auto",
              padding: "10px 18px",
              background: "var(--bg-surface)",
              borderBottom: "1px solid var(--border-strong)",
              display: "flex",
              flexDirection: "column",
              gap: 8,
            }}
          >
            <div style={{ fontSize: "var(--text-xs)", fontWeight: 650, color: "var(--text-secondary)" }}>
              {fmt(t.rooms.searchResultsHeading, { count: searchHits.length })}
            </div>
            {searchHits.length === 0 ? (
              <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)" }}>
                {fmt(t.rooms.searchEmpty, { query: lastSearchedQuery })}
              </div>
            ) : (
              searchHits.map((hit) => (
                <div
                  key={JSON.stringify([hit.message.room_id, hit.message.id])}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 10,
                    padding: "7px 10px",
                    borderRadius: 7,
                    background: "var(--bg-elevated)",
                    border: "1px solid var(--border-subtle)",
                  }}
                >
                  <div style={{ minWidth: 0, flex: 1 }}>
                    <div style={{ display: "flex", alignItems: "center", gap: 6, fontSize: "var(--text-xs)" }}>
                      <span className="pill slate mono">{hit.message.room_id}</span>
                      <span style={{ fontWeight: 600 }}>{hit.message.from_peer}</span>
                      <span className="mono" style={{ color: "var(--text-muted)" }}>
                        {formatTimestamp(hit.message.created_at, resolvedLocale)}
                      </span>
                    </div>
                    <div
                      style={{
                        fontSize: "var(--text-sm)",
                        color: "var(--text-primary)",
                        marginTop: 3,
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                        whiteSpace: "nowrap",
                      }}
                    >
                      {hit.snippet || hit.message.content}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => {
                      onSelectRoom(hit.message.room_id);
                      setSearchHits(null);
                    }}
                  >
                    {t.rooms.jumpToRoom}
                  </button>
                </div>
              ))
            )}
          </div>
        )}

        {roomApprovalAlerts.length > 0 && (
          <div className="banner offline">
            <div className="banner-left">
              <AlertTriangle size={15} />
              <span>
                <strong>{t.rooms.approvalBlocked}</strong>{" "}
                {roomApprovalAlerts[roomApprovalAlerts.length - 1].peer_id} (
                <span className="mono">
                  {roomApprovalAlerts[roomApprovalAlerts.length - 1].session_id}
                </span>
                ) — {roomApprovalAlerts[roomApprovalAlerts.length - 1].reason}
              </span>
            </div>
          </div>
        )}

        <div
          ref={timelineRef}
          className="chat-timeline"
          onScroll={handleTimelineScroll}
          onWheel={handleTimelineWheel}
        >
          {!selectedRoomId || (roomMessages.length === 0 && activeStreams.length === 0) ? (
            <div key={selectedRoomId || "__empty__"} className="empty-state detail-stage">
              <Sparkles size={22} />
              <div style={{ fontWeight: 600 }}>{t.rooms.emptyTitle}</div>
            </div>
          ) : (
            <div
              key={selectedRoomId}
              className="detail-stage"
              style={{ display: "flex", flexDirection: "column", gap: 12 }}
            >
              {roomMessages.map((msg) => {
                const msgDeliveries = deliveriesByMessage.get(msg.id) ?? [];
                const quote = findReplyQuote(roomMessages, msg);
                const isHuman = msg.from_peer === "human";
                const senderPeer = isHuman
                  ? undefined
                  : peers.find((p) => p.id === msg.from_peer);
                const senderKind = isHuman
                  ? null
                  : resolvePeerHarnessKind(msg.from_peer, peers);
                const senderIsRemote = senderPeer?.endpoint.kind === "remote";
                const senderCliOnly =
                  senderPeer?.permissions.dispatch_preference === "cli_only";
                const senderMeta = senderKind ? getHarnessMeta(senderKind) : null;
                return (
                  <article
                    key={msg.id}
                    className={`msg-card ${isHuman ? "human" : ""}`}
                  >
                    <div className="msg-card-row">
                      <PeerAvatar
                        peerId={isHuman ? t.rooms.humanSender : msg.from_peer}
                        harnessKind={senderKind}
                        avatarUrl={resolveAvatarUrl(msg.from_peer, senderKind)}
                        size={32}
                        isHuman={isHuman}
                      />
                      <div className="msg-card-main">
                        <div className="msg-head">
                          <div className="msg-sender">
                            <span>{isHuman ? t.rooms.humanSender : `@${msg.from_peer}`}</span>
                            {senderMeta && senderKind && (
                              <span className={`pill ${senderMeta.tone}`}>
                                {getHarnessShortLabel(t, senderKind)}
                              </span>
                            )}
                            {senderIsRemote && (
                              <span className="pill teal">{t.roster.remoteBadge}</span>
                            )}
                            {msg.from_session && (
                              <button
                                type="button"
                                className="pill slate mono msg-session-copy-pill"
                                title={t.sessiongraph.copySessionTooltip}
                                onClick={() => void handleCopySession(msg.from_session!)}
                              >
                                {msg.from_session.slice(0, 12)}
                              </button>
                            )}
                            {msg.hop_count > 0 && (
                              <span className="pill accent">
                                {fmt(t.rooms.hopBadge, { count: msg.hop_count })}
                              </span>
                            )}
                          </div>
                          <div className="msg-head-right">
                            {!isHuman && !senderIsRemote && (
                              <button
                                type="button"
                                className="msg-open-btn"
                                title={
                                  senderCliOnly
                                    ? t.rooms.openInTerminalTitle
                                    : t.rooms.openGuiAppTitle
                                }
                                onClick={() =>
                                  void handleOpenInApp(msg.from_peer, msg.from_session)
                                }
                              >
                                <ExternalLink size={12} />
                                <span>{t.rooms.openInApp}</span>
                              </button>
                            )}
                            <span
                              className="mono"
                              style={{ color: "var(--text-muted)" }}
                            >
                              {formatTimestamp(msg.created_at, resolvedLocale)}
                            </span>
                            {onSendRoomMessage && currentRoom && (
                              <button
                                type="button"
                                className="msg-open-btn"
                                aria-label={`${chat.reply} ${isHuman ? t.rooms.humanSender : `@${msg.from_peer}`}`}
                                onClick={() => setReplyTo(msg)}
                              >
                                {chat.reply}
                              </button>
                            )}
                          </div>
                        </div>

                        {!isHuman && msg.from_session && (
                          <WorkRecordPanel
                            roomId={selectedRoomId}
                            messageId={msg.id}
                            streaming={false}
                            steps={recentWorkRecords[msg.id]}
                          />
                        )}

                        {quote && (
                          <blockquote className="room-chat-quote">
                            <strong>{quote.from_peer === "human" ? t.rooms.humanSender : `@${quote.from_peer}`}</strong>
                            {" "}{quote.snippet}
                          </blockquote>
                        )}

                        <div className="msg-body">{msg.content}</div>

                        {msgDeliveries.length > 0 && (
                          <div className="msg-deliveries">
                            {msgDeliveries.map((d) => {
                              const canCancel =
                                Boolean(onCancelDelivery) &&
                                CANCELLABLE_DELIVERY_STATUSES.has(d.status);
                              const canRetry =
                                Boolean(onRetryDelivery) &&
                                RETRYABLE_DELIVERY_STATUSES.has(d.status);
                              const busy = busyDeliveries.has(d.id);
                              const waitReason =
                                d.remote_wait_reason || d.wait_reason || null;
                              const isWaiting =
                                d.status === "waiting_idle" ||
                                d.status === "remote_waiting";
                              const tooltipText = d.last_error
                                ? fmt(t.rooms.deliveryTooltipError, {
                                    error: d.last_error,
                                  })
                                : waitReason
                                  ? fmt(t.rooms.deliveryTooltipWaitReason, {
                                      reason: waitReason,
                                    })
                                  : fmt(t.rooms.deliveryTooltipAttempts, {
                                      attempts: d.attempts,
                                    });
                              const shortReason =
                                isWaiting && waitReason
                                  ? ` · ${waitReason.split(":")[0]}`
                                  : "";
                              return (
                                <span
                                  key={d.id}
                                  className={`pill ${DELIVERY_TONE[d.status] ?? "slate"} delivery-pill`}
                                  title={tooltipText}
                                >
                                  <span>
                                    → {d.target_peer}:{" "}
                                    {t.rooms.deliveryStatus[d.status] ?? d.status}
                                    {d.status === "remote_waiting" && d.remote_status
                                      ? ` (${t.rooms.deliveryStatus[d.remote_status] ?? d.remote_status})`
                                      : ""}
                                    {shortReason}
                                  </span>
                                  {canCancel && (
                                    <button
                                      type="button"
                                      className="delivery-pill-action"
                                      disabled={busy}
                                      title={t.rooms.cancelDeliveryTitle}
                                      aria-label={t.rooms.cancelDeliveryTitle}
                                      onClick={() =>
                                        void handleDeliveryAction(d.id, onCancelDelivery)
                                      }
                                    >
                                      <X size={10} />
                                    </button>
                                  )}
                                  {canRetry && (
                                    <button
                                      type="button"
                                      className="delivery-pill-action"
                                      disabled={busy}
                                      title={t.rooms.retryDeliveryTitle}
                                      aria-label={t.rooms.retryDeliveryTitle}
                                      onClick={() =>
                                        void handleDeliveryAction(d.id, onRetryDelivery)
                                      }
                                    >
                                      <RotateCcw size={10} />
                                    </button>
                                  )}
                                </span>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    </div>
                  </article>
                );
              })}

              {activeStreams.map((stream) => {
                const streamPeer = peers.find((p) => p.id === stream.peer_id);
                const streamKind = resolvePeerHarnessKind(stream.peer_id, peers);
                const streamCliOnly =
                  streamPeer?.permissions.dispatch_preference === "cli_only";
                return (
                  <article
                    key={stream.key}
                    className="msg-card streaming"
                  >
                    <div className="msg-card-row">
                      <PeerAvatar
                        peerId={stream.peer_id}
                        harnessKind={streamKind}
                        avatarUrl={resolveAvatarUrl(stream.peer_id, streamKind)}
                        size={32}
                      />
                      <div className="msg-card-main">
                        <div className="msg-head">
                          <div className="msg-sender">
                            <span>@{stream.peer_id}</span>
                            <button
                              type="button"
                              className="pill accent mono msg-session-copy-pill"
                              title={t.sessiongraph.copySessionTooltip}
                              onClick={() => void handleCopySession(stream.session_id)}
                            >
                              {stream.session_id.slice(0, 12)}
                            </button>
                            <span className="pill blue">{t.rooms.streaming}</span>
                          </div>
                          <div className="msg-head-right">
                            <button
                              type="button"
                              className="msg-open-btn"
                              title={
                                streamCliOnly
                                  ? t.rooms.openInTerminalTitle
                                  : t.rooms.openGuiAppTitle
                              }
                              onClick={() =>
                                void handleOpenInApp(stream.peer_id, stream.session_id)
                              }
                            >
                              <ExternalLink size={12} />
                              <span>{t.rooms.openInApp}</span>
                            </button>
                          </div>
                        </div>
                        {stream.steps.length > 0 && (
                          <WorkRecordPanel
                            roomId={selectedRoomId}
                            streaming={true}
                            steps={stream.steps}
                          />
                        )}
                        {stream.text.length > 0 && (
                          <div className="msg-body">
                            {stream.text}
                            <span className="stream-cursor" aria-hidden="true" />
                          </div>
                        )}
                      </div>
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </div>

        <div className="room-chat-overlay">
          {showScrollToBottom && (roomMessages.length > 0 || activeStreams.length > 0) && (
            <button
              type="button"
              className="timeline-scroll-bottom-btn"
              onClick={() => scrollToBottom("smooth")}
            >
              <ArrowDown size={13} />
              <span>{t.rooms.scrollToBottom}</span>
            </button>
          )}

          {toastMessage && (
            <div className="rooms-toast" role="status">
              <span>{toastMessage}</span>
              {toastAction && (
                <button type="button" className="btn btn-sm" onClick={() => {
                  if (toastTimerRef.current !== null) {
                    window.clearTimeout(toastTimerRef.current);
                    toastTimerRef.current = null;
                  }
                  const action = toastAction.run;
                  setToastMessage(null);
                  setToastAction(null);
                  action();
                }}>
                  {toastAction.label}
                </button>
              )}
            </div>
          )}
        </div>

        {currentRoom && onSendRoomMessage && (
          <div className="room-chat-composer">
            <RoomComposer
              key={currentRoom.id}
              room={currentRoom}
              peers={peers}
              sessions={sessions}
              locale={chatLocale}
              replyTo={replyTo}
              onCancelReply={() => {
                if (visit.active) setReplyTo(current => current === replyTo ? null : current);
              }}
              onSend={async payload => {
                await onSendRoomMessage(currentRoom.id, mapComposerSendPayload(currentRoom.id, payload));
              }}
              onCreateWorktree={onCreateWorktree ? async payload => {
                return onCreateWorktree(mapCreateWorktreePayload(
                  currentRoom.id, currentRoom.default_cwd, payload, chatLocale,
                ));
              } : undefined}
            />
          </div>
        )}
      </section>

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
          key={currentRoom.id}
          peers={peers}
          sessions={sessions}
          rooms={rooms}
          prefill={buildRoomSchedulePrefill(currentRoom)}
          onCreateSchedule={handleCreateRoomSchedule}
          onUpdateSchedule={async () => {}}
          onClose={() => setScheduleOpen(false)}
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
