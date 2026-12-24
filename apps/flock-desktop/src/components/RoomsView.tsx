import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  ArrowDown,
  Check,
  Cloud,
  Copy,
  ExternalLink,
  Pencil,
  RotateCcw,
  Search,
  Sparkles,
  Target,
  Trash2,
  X,
} from "lucide-react";
import { api, formatTimestamp, isTauriEnv } from "../api";
import {
  getHarnessMeta,
  getHarnessShortLabel,
  resolvePeerHarnessKind,
} from "../harnesses";
import { SelectDropdown } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { WorkRecordPanel } from "./WorkRecordPanel";
import { ConfirmDialog } from "./ui/AlertDialog";
import { UiSwitch } from "./ui/Switch";
import { UiTooltip } from "./ui/Tooltip";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  DeliveryStatus,
  GoalDetail,
  LiveStreamState,
  MessageSearchHit,
  PeerStatusSummary,
  Room,
  SessionRef,
  UpdateRoomRequest,
  WorkRecordStep,
} from "../types";

interface OpenInHarnessResult {
  mode: "terminal_session" | "app_activated" | "copied_fallback" | string;
  target: string;
  session_id?: string | null;
  command?: string | null;
  message: string;
}

async function copyToClipboard(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall back to textarea copy below
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

interface RoomsViewProps {
  rooms: Room[];
  selectedRoomId: string;
  onSelectRoom: (roomId: string) => void;
  messages: ChatMessage[];
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  liveStreams: Record<string, LiveStreamState>;
  recentWorkRecords: Record<string, WorkRecordStep[]>;
  approvalAlerts: ApprovalBlockedPayload[];
  paused: boolean;
  onUpdateRoom: (id: string, body: UpdateRoomRequest) => Promise<void>;
  onDeleteRoom: (id: string) => Promise<void>;
  onCancelDelivery?: (id: string) => Promise<void>;
  onRetryDelivery?: (id: string) => Promise<void>;
  peerAvatars?: Record<string, string>;
  goalDetail?: GoalDetail | null;
  onOpenGoal?: (goalId: string) => void;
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
  messages,
  deliveries,
  peers,
  sessions,
  liveStreams,
  recentWorkRecords,
  approvalAlerts,
  paused,
  onUpdateRoom,
  onDeleteRoom,
  onCancelDelivery,
  onRetryDelivery,
  peerAvatars,
  goalDetail,
  onOpenGoal,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [showArchived, setShowArchived] = useState(false);

  const [editingRoomTitle, setEditingRoomTitle] = useState(false);
  const [draftRoomTitle, setDraftRoomTitle] = useState("");
  const [roomActionBusy, setRoomActionBusy] = useState(false);
  const [deleteTargetRoom, setDeleteTargetRoom] = useState<Room | null>(null);
  const [copiedRoomId, setCopiedRoomId] = useState<string | null>(null);

  const [searchQuery, setSearchQuery] = useState("");
  const [searchScope, setSearchScope] = useState<"all" | "current">("all");
  const [searching, setSearching] = useState(false);
  const [searchHits, setSearchHits] = useState<MessageSearchHit[] | null>(null);
  const [lastSearchedQuery, setLastSearchedQuery] = useState("");
  const [toastMessage, setToastMessage] = useState<string | null>(null);
  const [busyDeliveryId, setBusyDeliveryId] = useState<string | null>(null);
  const [showScrollToBottom, setShowScrollToBottom] = useState(false);
  const [cloudOptInOverrides, setCloudOptInOverrides] = useState<
    Record<string, string[]>
  >({});
  const [cloudOptInBusyPeer, setCloudOptInBusyPeer] = useState<string | null>(null);

  const timelineRef = useRef<HTMLDivElement | null>(null);
  const stickyBottomRef = useRef(true);
  const lastScrollTopRef = useRef(0);
  const smoothScrollingRef = useRef(false);
  const lastRoomIdRef = useRef(selectedRoomId);
  const toastTimerRef = useRef<number | null>(null);
  const copiedRoomTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      if (copiedRoomTimerRef.current !== null) {
        window.clearTimeout(copiedRoomTimerRef.current);
      }
    };
  }, []);

  const showToast = (msg: string) => {
    setToastMessage(msg);
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
    }
    toastTimerRef.current = window.setTimeout(() => {
      setToastMessage(null);
      toastTimerRef.current = null;
    }, 3200);
  };

  const currentRoom = useMemo(
    () => rooms.find((r) => r.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId]
  );

  useEffect(() => {
    setEditingRoomTitle(false);
    setDraftRoomTitle(currentRoom?.title || selectedRoomId);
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
      cloudOptInOverrides[currentRoom.id] ??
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

  useEffect(() => {
    if (!currentRoom) return;
    const server = currentRoom.cloud_opt_in_peers ?? [];
    setCloudOptInOverrides((prev) => {
      const pending = prev[currentRoom.id];
      if (!pending) return prev;
      if (JSON.stringify(pending) !== JSON.stringify(server)) return prev;
      const next = { ...prev };
      delete next[currentRoom.id];
      return next;
    });
  }, [currentRoom]);

  const sortedRooms = useMemo(() => {
    const visible = showArchived ? rooms : rooms.filter((r) => !r.archived);
    return [...visible].sort((a, b) => b.updated_at - a.updated_at);
  }, [rooms, showArchived]);

  const roomMessages = useMemo(
    () =>
      messages
        .filter((m) => m.room_id === selectedRoomId)
        .sort((a, b) => a.created_at - b.created_at),
    [messages, selectedRoomId]
  );

  const deliveriesByMessage = useMemo(() => {
    const map = new Map<string, DeliveryRecord[]>();
    for (const d of deliveries) {
      const arr = map.get(d.message_id) ?? [];
      arr.push(d);
      map.set(d.message_id, arr);
    }
    return map;
  }, [deliveries]);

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
  }, [roomMessages.length, streamScrollSignature, selectedRoomId]);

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
    if (ok) {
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
    const matchedPeer = peers.find((p) => p.id === peerId);
    const kind = matchedPeer?.harness_kind ?? resolvePeerHarnessKind(peerId, peers);
    const dispatchPreference = matchedPeer?.permissions.dispatch_preference ?? null;
    const workspacePath =
      sessions.find(
        (s) => s.peer_id === peerId && (!sessionId || s.session_id === sessionId)
      )?.workspace_path ?? null;

    if (!isTauriEnv()) {
      if (sessionId) {
        const ok = await copyToClipboard(sessionId);
        if (ok) {
          showToast(t.rooms.copiedSessionToast);
        }
      }
      return;
    }

    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<OpenInHarnessResult>("open_in_harness", {
        harnessKind: kind === "remote" ? peerId : kind,
        sessionId: sessionId ?? null,
        workspacePath,
        dispatchPreference,
      });
      if (res.mode === "terminal_session") {
        showToast(fmt(t.rooms.openedTerminalToast, { target: res.target }));
      } else if (res.mode === "app_activated") {
        if (sessionId) {
          await copyToClipboard(sessionId);
          showToast(fmt(t.rooms.openedAppCopiedToast, { target: res.target }));
        } else {
          showToast(fmt(t.rooms.openedAppToast, { target: res.target }));
        }
      } else {
        await copyToClipboard(res.command || sessionId || "");
        showToast(t.rooms.copiedFallbackToast);
      }
    } catch {
      showToast(t.rooms.openFailedToast);
    }
  };

  const handleSaveRename = async () => {
    const trimmed = draftRoomTitle.trim();
    if (!trimmed || !selectedRoomId || roomActionBusy) return;
    setRoomActionBusy(true);
    try {
      await onUpdateRoom(selectedRoomId, { title: trimmed });
      setEditingRoomTitle(false);
    } finally {
      setRoomActionBusy(false);
    }
  };

  const handleToggleCloudOptIn = async (peerId: string, enabled: boolean) => {
    if (!currentRoom || roomActionBusy || cloudOptInBusyPeer) return;
    const roomId = currentRoom.id;
    const base =
      cloudOptInOverrides[roomId] ?? currentRoom.cloud_opt_in_peers ?? [];
    const next = enabled
      ? Array.from(new Set([...base, peerId]))
      : base.filter((id) => id !== peerId);
    setCloudOptInOverrides((prev) => ({ ...prev, [roomId]: next }));
    setCloudOptInBusyPeer(peerId);
    try {
      await onUpdateRoom(roomId, { cloud_opt_in_peers: next });
      showToast(t.rooms.cloudOptInSavedToast);
    } catch (err) {
      setCloudOptInOverrides((prev) => ({ ...prev, [roomId]: base }));
      showToast(
        fmt(t.rooms.cloudOptInFailedToast, {
          error: err instanceof Error ? err.message : String(err),
        })
      );
    } finally {
      setCloudOptInBusyPeer(null);
    }
  };

  const handleToggleArchive = async (targetRoom: Room | null = currentRoom) => {
    if (!targetRoom || roomActionBusy) return;
    const nextArchived = !targetRoom.archived;
    setRoomActionBusy(true);
    try {
      await onUpdateRoom(targetRoom.id, { archived: nextArchived });
      if (nextArchived && !showArchived && targetRoom.id === selectedRoomId) {
        const nextActive = rooms.find(
          (r) => !r.archived && r.id !== targetRoom.id
        );
        onSelectRoom(nextActive?.id ?? "");
      }
    } finally {
      setRoomActionBusy(false);
    }
  };

  const handleConfirmDeleteRoom = async () => {
    if (!deleteTargetRoom || roomActionBusy) return;
    setRoomActionBusy(true);
    try {
      await onDeleteRoom(deleteTargetRoom.id);
      setDeleteTargetRoom(null);
    } finally {
      setRoomActionBusy(false);
    }
  };

  const handleSearchMessages = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const q = searchQuery.trim();
    if (!q) {
      setSearchHits(null);
      setLastSearchedQuery("");
      return;
    }
    setSearching(true);
    try {
      const hits = await api.searchMessages(
        q,
        searchScope === "current" && selectedRoomId ? selectedRoomId : undefined,
        50
      );
      setSearchHits(hits);
      setLastSearchedQuery(q);
    } catch {
      setSearchHits([]);
      setLastSearchedQuery(q);
    } finally {
      setSearching(false);
    }
  };

  const handleDeliveryAction = async (
    id: string,
    fn?: (deliveryId: string) => Promise<void>
  ) => {
    if (!fn || busyDeliveryId) return;
    setBusyDeliveryId(id);
    try {
      await fn(id);
    } finally {
      setBusyDeliveryId(null);
    }
  };

  return (
    <div className="split-view">
      {/* Room Sidebar */}
      <aside className="list-pane">
        <div className="pane-header">
          <span>{fmt(t.rooms.roomsHeading, { count: sortedRooms.length })}</span>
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
              <div
                key={room.id}
                role="button"
                tabIndex={0}
                className={`list-row room-list-item ${selectedRoomId === room.id ? "active" : ""}`}
                onClick={() => onSelectRoom(room.id)}
                onKeyDown={(e) => {
                  if (
                    e.target === e.currentTarget &&
                    (e.key === "Enter" || e.key === " ")
                  ) {
                    e.preventDefault();
                    onSelectRoom(room.id);
                  }
                }}
              >
                <div className="list-row-top">
                  <span className="list-row-title">{room.title || room.id}</span>
                  {(room.cloud_opt_in_peers?.length ?? 0) > 0 && (
                    <span
                      className="pill"
                      style={{
                        fontSize: 10,
                        padding: "1px 6px",
                        background: "rgba(245, 158, 11, 0.14)",
                        color: "#d97706",
                      }}
                    >
                      {fmt(t.rooms.cloudOptInBadge, {
                        count: room.cloud_opt_in_peers?.length ?? 0,
                      })}
                    </span>
                  )}
                  {room.archived && (
                    <span className="pill slate">{t.rooms.archivedBadge}</span>
                  )}
                </div>
                <div className="list-row-sub">
                  <span className="mono" title={room.id}>{room.id}</span>
                  <span>{formatTimestamp(room.updated_at, resolvedLocale)}</span>
                </div>
                <div className="room-row-actions">
                  <UiTooltip
                    content={room.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                    side="top"
                  >
                    <button
                      type="button"
                      className="room-row-action-btn"
                      aria-label={room.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                      disabled={roomActionBusy}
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
                      disabled={roomActionBusy}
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

      {/* Active Room Timeline (Read-Only Observation) */}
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
                      disabled={
                        roomActionBusy || cloudOptInBusyPeer === peer.id
                      }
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
                      disabled={
                        roomActionBusy || cloudOptInBusyPeer === peerId
                      }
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
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
          </div>
          <SelectDropdown
            size="sm"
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

        {goalDetail && (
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
                  key={hit.message.id}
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
                              const busy = busyDeliveryId === d.id;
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
          </div>
        )}
      </section>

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
        busy={roomActionBusy}
        onConfirm={handleConfirmDeleteRoom}
      />
    </div>
  );
};
