import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  Check,
  MessageSquarePlus,
  Pencil,
  Search,
  Send,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import { api, formatTimestamp } from "../api";
import {
  getHarnessLabel,
  getHarnessMeta,
  getHarnessShortLabel,
  resolvePeerHarnessKind,
} from "../harnesses";
import { PeerAvatar } from "./PeerAvatar";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  DeliveryStatus,
  MessageSearchHit,
  PeerStatusSummary,
  Room,
  SessionRef,
  SessionStrategy,
  StreamDeltaPayload,
  TargetRoute,
  UpdateRoomRequest,
} from "../types";

export interface RoomPreselect {
  peerId?: string;
  sessionId?: string;
  title?: string;
  workspace?: string;
  nonce: number;
}

interface RoomsViewProps {
  rooms: Room[];
  selectedRoomId: string;
  onSelectRoom: (roomId: string) => void;
  messages: ChatMessage[];
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  streamBuffers: Record<string, StreamDeltaPayload>;
  approvalAlerts: ApprovalBlockedPayload[];
  paused: boolean;
  onSendMessage: (
    roomId: string,
    content: string,
    targets: TargetRoute[]
  ) => Promise<void>;
  onUpdateRoom: (id: string, body: UpdateRoomRequest) => Promise<void>;
  onDeleteRoom: (id: string) => Promise<void>;
  pendingPreselect?: RoomPreselect | null;
  peerAvatars?: Record<string, string>;
}

const DELIVERY_TONE: Record<DeliveryStatus, string> = {
  queued: "slate",
  waiting_idle: "amber",
  debouncing: "blue",
  dispatched: "accent",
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
  streamBuffers,
  approvalAlerts,
  paused,
  onSendMessage,
  onUpdateRoom,
  onDeleteRoom,
  pendingPreselect,
  peerAvatars,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [content, setContent] = useState("");
  const [selectedTargets, setSelectedTargets] = useState<string[]>([]);
  const [strategyKind, setStrategyKind] = useState<"auto" | "new" | "existing">("auto");
  const [existingSessionId, setExistingSessionId] = useState("");
  const [newSessionCwd, setNewSessionCwd] = useState("");
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [showArchived, setShowArchived] = useState(false);

  const [editingRoomTitle, setEditingRoomTitle] = useState(false);
  const [draftRoomTitle, setDraftRoomTitle] = useState("");
  const [roomActionBusy, setRoomActionBusy] = useState(false);

  const [searchQuery, setSearchQuery] = useState("");
  const [searchScope, setSearchScope] = useState<"all" | "current">("all");
  const [searching, setSearching] = useState(false);
  const [searchHits, setSearchHits] = useState<MessageSearchHit[] | null>(null);
  const [lastSearchedQuery, setLastSearchedQuery] = useState("");

  const timelineEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!pendingPreselect) return;
    if (pendingPreselect.peerId) {
      setSelectedTargets([pendingPreselect.peerId]);
      const mention = `@${pendingPreselect.peerId}`;
      setContent((prev) =>
        prev.includes(mention)
          ? prev
          : prev.trim().length === 0
            ? `${mention} `
            : `${mention} ${prev}`
      );
    }
    if (pendingPreselect.sessionId) {
      setStrategyKind("existing");
      setExistingSessionId(pendingPreselect.sessionId);
    }
    if (pendingPreselect.workspace) {
      setNewSessionCwd(pendingPreselect.workspace);
    }
  }, [pendingPreselect]);

  const currentRoom = useMemo(
    () => rooms.find((r) => r.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId]
  );

  useEffect(() => {
    setEditingRoomTitle(false);
    setDraftRoomTitle(currentRoom?.title || selectedRoomId);
  }, [selectedRoomId, currentRoom?.title]);

  useEffect(() => {
    setSelectedTargets([]);
    setSendError(null);
  }, [selectedRoomId]);

  const archivedCount = useMemo(
    () => rooms.filter((r) => r.archived).length,
    [rooms]
  );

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
      Object.values(streamBuffers).filter(
        (s) => s.delta.length > 0 && (!s.room_id || s.room_id === selectedRoomId)
      ),
    [streamBuffers, selectedRoomId]
  );

  useEffect(() => {
    timelineEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [roomMessages.length, activeStreams.length, selectedRoomId]);

  const knownPeerIds = useMemo(() => new Set(peers.map((p) => p.id)), [peers]);

  const resolveAvatarUrl = (peerId: string, kind?: ReturnType<typeof resolvePeerHarnessKind> | null) => {
    if (!peerAvatars) return undefined;
    if (peerAvatars[peerId]) return peerAvatars[peerId];
    if (kind) {
      const defaultId = getHarnessMeta(kind).defaultPeerId;
      if (peerAvatars[defaultId]) return peerAvatars[defaultId];
    }
    return undefined;
  };

  const parsedMentionTargets = useMemo(() => {
    const found = new Set<string>(selectedTargets);
    const matches = content.matchAll(/@([a-zA-Z0-9_-]+)/g);
    for (const m of matches) {
      const candidate = m[1].toLowerCase();
      if (knownPeerIds.has(candidate)) {
        found.add(candidate);
      }
    }
    return Array.from(found);
  }, [content, selectedTargets, knownPeerIds]);

  const isArchivedRoom = Boolean(currentRoom?.archived);
  const isNewRoom = roomMessages.length === 0;

  const roomInitiatorPeerId = useMemo(() => {
    if (roomMessages.length === 0) return null;
    const firstMsg = roomMessages[0];
    if (firstMsg.from_peer !== "human" && knownPeerIds.has(firstMsg.from_peer)) {
      return firstMsg.from_peer;
    }
    const firstDeliveries = deliveriesByMessage.get(firstMsg.id) ?? [];
    for (const d of firstDeliveries) {
      if (d.target_peer !== "human" && knownPeerIds.has(d.target_peer)) {
        return d.target_peer;
      }
    }
    for (const m of roomMessages) {
      if (m.from_peer !== "human" && knownPeerIds.has(m.from_peer)) {
        return m.from_peer;
      }
    }
    for (const m of firstMsg.content.matchAll(/@([a-zA-Z0-9_-]+)/g)) {
      const candidate = m[1].toLowerCase();
      if (knownPeerIds.has(candidate)) {
        return candidate;
      }
    }
    return null;
  }, [roomMessages, deliveriesByMessage, knownPeerIds]);

  const effectiveTargetIds = useMemo(() => {
    if (parsedMentionTargets.length > 0) {
      return parsedMentionTargets;
    }
    if (!isNewRoom && roomInitiatorPeerId) {
      return [roomInitiatorPeerId];
    }
    return [];
  }, [parsedMentionTargets, isNewRoom, roomInitiatorPeerId]);

  const availableSessionsForTargets = useMemo(() => {
    if (effectiveTargetIds.length === 0) return sessions;
    const targetSet = new Set(effectiveTargetIds);
    return sessions.filter((s) => targetSet.has(s.peer_id));
  }, [sessions, effectiveTargetIds]);

  const knownWorkspaces = useMemo(() => {
    const seen = new Set<string>();
    for (const s of sessions) {
      const ws = s.workspace_path?.trim();
      if (ws) seen.add(ws);
    }
    return Array.from(seen).slice(0, 30);
  }, [sessions]);

  const toggleTargetChip = (peerId: string) => {
    setSendError(null);
    if (parsedMentionTargets.includes(peerId)) {
      setSelectedTargets((prev) => prev.filter((id) => id !== peerId));
      const escaped = peerId.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      setContent((prev) =>
        prev
          .replace(new RegExp(`(^|\\s)@${escaped}(?=\\s|$)`, "gi"), "$1")
          .replace(/[ \t]{2,}/g, " ")
          .trimStart()
      );
      return;
    }
    setSelectedTargets((prev) => [...prev, peerId]);
    if (!content.toLowerCase().includes(`@${peerId}`)) {
      setContent((prev) =>
        prev.trim().length === 0 ? `@${peerId} ` : `${prev.trimEnd()} @${peerId} `
      );
    }
  };

  const handleCreateNewRoom = () => {
    const slug = `room-${Math.random().toString(36).slice(2, 8)}`;
    onSelectRoom(slug);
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

  const handleToggleArchive = async () => {
    if (!currentRoom || roomActionBusy) return;
    const nextArchived = !currentRoom.archived;
    setRoomActionBusy(true);
    try {
      await onUpdateRoom(currentRoom.id, { archived: nextArchived });
      if (nextArchived && !showArchived) {
        const nextActive = rooms.find(
          (r) => !r.archived && r.id !== currentRoom.id
        );
        onSelectRoom(nextActive?.id ?? "");
      }
    } finally {
      setRoomActionBusy(false);
    }
  };

  const handleDeleteCurrentRoom = async () => {
    if (!currentRoom || roomActionBusy) return;
    const ok = window.confirm(
      fmt(t.rooms.deleteRoomConfirm, { title: currentRoom.title || currentRoom.id })
    );
    if (!ok) return;
    setRoomActionBusy(true);
    try {
      await onDeleteRoom(currentRoom.id);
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
        searchScope === "current" ? selectedRoomId : undefined,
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

  const handleSubmit = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    if (isArchivedRoom) return;
    const trimmed = content.trim();
    if (!trimmed || sending) return;

    if (effectiveTargetIds.length === 0) {
      setSendError(t.rooms.newRoomMentionRequired);
      return;
    }

    const trimmedCwd = newSessionCwd.trim();
    const strategy: SessionStrategy =
      strategyKind === "new"
        ? trimmedCwd
          ? { kind: "new", cwd: trimmedCwd }
          : { kind: "new" }
        : strategyKind === "existing" && existingSessionId
        ? { kind: "existing", session_id: existingSessionId }
        : { kind: "auto" };

    const targets: TargetRoute[] = effectiveTargetIds.map((peer_id) => ({
      peer_id,
      session_strategy: strategy,
    }));

    setSending(true);
    setSendError(null);
    try {
      await onSendMessage(selectedRoomId || "default", trimmed, targets);
      setContent("");
      setSelectedTargets([]);
    } catch (err) {
      setSendError(err instanceof Error ? err.message : String(err));
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="split-view">
      {/* Room Sidebar */}
      <aside className="list-pane">
        <div className="pane-header">
          <span>{fmt(t.rooms.roomsHeading, { count: sortedRooms.length })}</span>
          <button
            type="button"
            className="btn btn-sm"
            onClick={handleCreateNewRoom}
            title={t.rooms.newRoomTitle}
          >
            <MessageSquarePlus size={13} />
            {t.rooms.newRoomBtn}
          </button>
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
          <label style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={showArchived}
              onChange={(e) => {
                const checked = e.target.checked;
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
            <button
              type="button"
              className={`list-row ${selectedRoomId === "default" ? "active" : ""}`}
              onClick={() => onSelectRoom("default")}
            >
              <div className="list-row-top">
                <span className="list-row-title"># default</span>
                <span className="pill slate">{t.rooms.newBadge}</span>
              </div>
              <div className="list-row-sub">
                <span>{t.rooms.defaultRoomSub}</span>
              </div>
            </button>
          ) : sortedRooms.length === 0 ? (
            <div className="empty-state" style={{ padding: "24px 12px", fontSize: "var(--text-xs)" }}>
              {!showArchived && archivedCount > 0
                ? t.rooms.noActiveRooms
                : t.rooms.emptyFilteredRooms}
            </div>
          ) : (
            sortedRooms.map((room) => (
              <button
                key={room.id}
                type="button"
                className={`list-row ${selectedRoomId === room.id ? "active" : ""}`}
                onClick={() => onSelectRoom(room.id)}
              >
                <div className="list-row-top">
                  <span className="list-row-title">{room.title || room.id}</span>
                  {room.archived && (
                    <span className="pill slate">{t.rooms.archivedBadge}</span>
                  )}
                </div>
                <div className="list-row-sub">
                  <span className="mono">{room.id}</span>
                  <span>{formatTimestamp(room.updated_at, resolvedLocale)}</span>
                </div>
              </button>
            ))
          )}
        </div>
      </aside>

      {/* Active Room Timeline & Composer */}
      <section className="chat-pane">
        <div className="chat-header" style={{ gap: 12, flexWrap: "wrap" }}>
          <div style={{ minWidth: 0, flex: "1 1 220px" }}>
            {editingRoomTitle ? (
              <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <input
                  type="text"
                  className="input"
                  style={{ padding: "4px 8px", fontSize: "var(--text-base)", flex: 1, maxWidth: 280 }}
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
              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <span style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                  {currentRoom?.title ||
                    fmt(t.rooms.roomFallbackTitle, { id: selectedRoomId })}
                </span>
                {currentRoom?.archived && (
                  <span className="pill slate">{t.rooms.archivedBadge}</span>
                )}
                {currentRoom && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    style={{ padding: "2px 6px" }}
                    title={t.rooms.renameTitle}
                    onClick={() => {
                      setDraftRoomTitle(currentRoom.title || currentRoom.id);
                      setEditingRoomTitle(true);
                    }}
                  >
                    <Pencil size={12} />
                  </button>
                )}
              </div>
            )}
            <div className="mono" style={{ color: "var(--text-muted)" }}>
              {fmt(
                roomMessages.length === 1
                  ? t.rooms.roomMetaSingular
                  : t.rooms.roomMeta,
                { id: selectedRoomId, count: roomMessages.length }
              )}
            </div>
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
                  onClick={() => void handleToggleArchive()}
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
                  onClick={() => void handleDeleteCurrentRoom()}
                >
                  <Trash2 size={12} />
                  {t.rooms.deleteRoom}
                </button>
              </>
            )}
          </div>
        </div>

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
          <div style={{ position: "relative", flex: "1 1 220px" }}>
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
              style={{ width: "100%", padding: "5px 10px 5px 28px", fontSize: "var(--text-sm)" }}
              placeholder={t.rooms.searchPlaceholder}
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
          </div>
          <select
            className="select"
            style={{ padding: "5px 8px", fontSize: "var(--text-xs)" }}
            value={searchScope}
            onChange={(e) => setSearchScope(e.target.value as "all" | "current")}
          >
            <option value="all">{t.rooms.searchAllRooms}</option>
            <option value="current">{t.rooms.searchCurrentRoom}</option>
          </select>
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

        {approvalAlerts.length > 0 && (
          <div className="banner offline">
            <div className="banner-left">
              <AlertTriangle size={15} />
              <span>
                <strong>{t.rooms.approvalBlocked}</strong>{" "}
                {approvalAlerts[approvalAlerts.length - 1].peer_id} (
                <span className="mono">
                  {approvalAlerts[approvalAlerts.length - 1].session_id}
                </span>
                ) — {approvalAlerts[approvalAlerts.length - 1].reason}
              </span>
            </div>
          </div>
        )}

        <div className="chat-timeline">
          {roomMessages.length === 0 && activeStreams.length === 0 ? (
            <div className="empty-state">
              <Sparkles size={24} />
              <div style={{ fontWeight: 600 }}>{t.rooms.emptyTitle}</div>
              <div style={{ maxWidth: 460 }}>
                {t.rooms.emptyDescPrefix}{" "}
                <span className="mono">@antigravity</span>,{" "}
                <span className="mono">@dsh</span>,{" "}
                <span className="mono">@claude</span>,{" "}
                <span className="mono">@codex</span>,{" "}
                <span className="mono">@opencode</span>{" "}
                {t.rooms.emptyDescOr}{" "}
                <span className="mono">@gemini</span>{" "}
                {t.rooms.emptyDescSuffix}
              </div>
            </div>
          ) : (
            <>
              {roomMessages.map((msg) => {
                const msgDeliveries = deliveriesByMessage.get(msg.id) ?? [];
                const isHuman = msg.from_peer === "human";
                const senderKind = isHuman
                  ? null
                  : resolvePeerHarnessKind(msg.from_peer, peers);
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
                            {msg.from_session && (
                              <span className="pill slate mono">
                                {msg.from_session.slice(0, 12)}
                              </span>
                            )}
                            {msg.hop_count > 0 && (
                              <span className="pill accent">
                                {fmt(t.rooms.hopBadge, { count: msg.hop_count })}
                              </span>
                            )}
                          </div>
                          <span
                            className="mono"
                            style={{ color: "var(--text-muted)" }}
                          >
                            {formatTimestamp(msg.created_at, resolvedLocale)}
                          </span>
                        </div>

                        <div className="msg-body">{msg.content}</div>

                        {msgDeliveries.length > 0 && (
                          <div className="msg-deliveries">
                            {msgDeliveries.map((d) => (
                              <span
                                key={d.id}
                                className={`pill ${DELIVERY_TONE[d.status] ?? "slate"}`}
                                title={
                                  d.last_error
                                    ? fmt(t.rooms.deliveryTooltipError, {
                                        error: d.last_error,
                                      })
                                    : fmt(t.rooms.deliveryTooltipAttempts, {
                                        attempts: d.attempts,
                                      })
                                }
                              >
                                → {d.target_peer}:{" "}
                                {t.rooms.deliveryStatus[d.status] ?? d.status}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  </article>
                );
              })}

              {activeStreams.map((stream) => {
                const streamKind = resolvePeerHarnessKind(stream.peer_id, peers);
                return (
                  <article
                    key={`${stream.peer_id}:${stream.session_id}`}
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
                            <span>{stream.peer_id}</span>
                            <span className="pill accent mono">
                              {stream.session_id.slice(0, 12)}
                            </span>
                            <span className="pill blue">{t.rooms.streaming}</span>
                          </div>
                        </div>
                        <div className="msg-body">{stream.delta}</div>
                      </div>
                    </div>
                  </article>
                );
              })}
            </>
          )}
          <div ref={timelineEndRef} />
        </div>

        {/* Composer */}
        {isArchivedRoom ? (
          <div className="composer-archived-banner" role="status">
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <Archive size={15} />
              <span>{t.rooms.archivedReadOnlyNotice}</span>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={roomActionBusy}
              onClick={() => void handleToggleArchive()}
            >
              <ArchiveRestore size={12} />
              {t.rooms.unarchiveRoom}
            </button>
          </div>
        ) : (
        <form className="composer" onSubmit={handleSubmit}>
          <div className="composer-toolbar">
            <div className="mention-chips">
              <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.rooms.routeTo}
              </span>
              {peers.map((peer) => {
                const isSelected = parsedMentionTargets.includes(peer.id);
                const isDefaultInitiator =
                  !isNewRoom &&
                  parsedMentionTargets.length === 0 &&
                  peer.id === roomInitiatorPeerId;
                return (
                  <button
                    key={peer.id}
                    type="button"
                    className={`chip-btn ${isSelected ? "selected" : ""} ${
                      isDefaultInitiator ? "default-target" : ""
                    }`}
                    onClick={() => toggleTargetChip(peer.id)}
                    title={`${peer.display_name} (${getHarnessLabel(t, peer.harness_kind)})`}
                  >
                    <PeerAvatar
                      peerId={peer.id}
                      harnessKind={peer.harness_kind}
                      avatarUrl={resolveAvatarUrl(peer.id, peer.harness_kind)}
                      size={16}
                    />
                    <span>@{peer.id}</span>
                    <span
                      className={`dot ${peer.online ? "green" : "gray"}`}
                      aria-hidden="true"
                    />
                  </button>
                );
              })}
            </div>

            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
              <select
                className="select"
                style={{ padding: "3px 8px", fontSize: "var(--text-xs)" }}
                value={strategyKind}
                onChange={(e) =>
                  setStrategyKind(e.target.value as "auto" | "new" | "existing")
                }
                aria-label={t.rooms.strategyAria}
              >
                <option value="auto">{t.rooms.strategyAuto}</option>
                <option value="new">{t.rooms.strategyNew}</option>
                <option value="existing">{t.rooms.strategyExisting}</option>
              </select>

              {strategyKind === "new" && (
                <>
                  <input
                    type="text"
                    list="room-new-cwd-list"
                    className="input mono"
                    style={{ padding: "3px 8px", fontSize: "var(--text-xs)", width: 200 }}
                    value={newSessionCwd}
                    onChange={(e) => setNewSessionCwd(e.target.value)}
                    placeholder={t.rooms.newCwdPlaceholder}
                    aria-label={t.rooms.newCwdAria}
                  />
                  <datalist id="room-new-cwd-list">
                    {knownWorkspaces.map((ws) => (
                      <option key={ws} value={ws} />
                    ))}
                  </datalist>
                </>
              )}

              {strategyKind === "existing" && (
                <select
                  className="select"
                  style={{ padding: "3px 8px", fontSize: "var(--text-xs)", maxWidth: 240 }}
                  value={existingSessionId}
                  onChange={(e) => setExistingSessionId(e.target.value)}
                  aria-label={t.rooms.sessionAria}
                >
                  <option value="">{t.rooms.chooseSession}</option>
                  {existingSessionId &&
                    !availableSessionsForTargets.some(
                      (s) => s.session_id === existingSessionId
                    ) && (
                      <option value={existingSessionId}>
                        {existingSessionId}
                      </option>
                    )}
                  {availableSessionsForTargets.map((s) => {
                    const wsBase = s.workspace_path
                      ? s.workspace_path.split("/").filter(Boolean).pop()
                      : undefined;
                    const labelParts = [
                      `@${s.peer_id}: ${s.title || s.session_id.slice(0, 12)}`,
                      wsBase ? `[${wsBase}]` : null,
                      `(${s.run_state})`,
                    ].filter(Boolean);
                    return (
                      <option key={`${s.peer_id}:${s.session_id}`} value={s.session_id}>
                        {labelParts.join(" ")}
                      </option>
                    );
                  })}
                </select>
              )}
            </div>
          </div>

          {!isNewRoom && roomInitiatorPeerId && parsedMentionTargets.length === 0 && (
            <div className="composer-route-hint">
              {fmt(t.rooms.defaultInitiatorHint, { peer: roomInitiatorPeerId })}
            </div>
          )}

          {isNewRoom && parsedMentionTargets.length === 0 && (
            <div className="composer-route-hint warn">
              {t.rooms.newRoomMentionRequired}
            </div>
          )}

          {sendError && (
            <div style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>{sendError}</div>
          )}

          <div className="composer-row">
            <textarea
              className="composer-textarea"
              placeholder={
                isNewRoom
                  ? t.rooms.composerPlaceholderNew
                  : roomInitiatorPeerId
                    ? fmt(t.rooms.composerPlaceholderExisting, {
                        peer: roomInitiatorPeerId,
                      })
                    : t.rooms.composerPlaceholder
              }
              value={content}
              onChange={(e) => {
                setContent(e.target.value);
                if (sendError) setSendError(null);
              }}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  void handleSubmit();
                }
              }}
            />
            <button
              type="submit"
              className="btn btn-primary"
              disabled={sending || !content.trim() || effectiveTargetIds.length === 0}
            >
              <Send size={14} />
              {sending ? t.rooms.sending : t.rooms.send}
            </button>
          </div>
        </form>
        )}
      </section>
    </div>
  );
};
