import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  MessageSquarePlus,
  Send,
  Sparkles,
} from "lucide-react";
import { formatTimestamp } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  DeliveryStatus,
  PeerStatusSummary,
  Room,
  SessionRef,
  SessionStrategy,
  StreamDeltaPayload,
  TargetRoute,
} from "../types";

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
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [content, setContent] = useState("");
  const [selectedTargets, setSelectedTargets] = useState<string[]>([]);
  const [strategyKind, setStrategyKind] = useState<"auto" | "new" | "existing">("auto");
  const [existingSessionId, setExistingSessionId] = useState("");
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const timelineEndRef = useRef<HTMLDivElement | null>(null);

  const sortedRooms = useMemo(
    () => [...rooms].sort((a, b) => b.updated_at - a.updated_at),
    [rooms]
  );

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

  const availableSessionsForTargets = useMemo(() => {
    if (parsedMentionTargets.length === 0) return sessions;
    const targetSet = new Set(parsedMentionTargets);
    return sessions.filter((s) => targetSet.has(s.peer_id));
  }, [sessions, parsedMentionTargets]);

  const toggleTargetChip = (peerId: string) => {
    setSelectedTargets((prev) =>
      prev.includes(peerId)
        ? prev.filter((id) => id !== peerId)
        : [...prev, peerId]
    );
    if (!content.includes(`@${peerId}`)) {
      setContent((prev) =>
        prev.trim().length === 0 ? `@${peerId} ` : `${prev.trimEnd()} @${peerId} `
      );
    }
  };

  const handleCreateNewRoom = () => {
    const slug = `room-${Math.random().toString(36).slice(2, 8)}`;
    onSelectRoom(slug);
  };

  const handleSubmit = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const trimmed = content.trim();
    if (!trimmed || sending) return;

    const targetIds =
      parsedMentionTargets.length > 0
        ? parsedMentionTargets
        : peers.filter((p) => p.permissions.can_be_called).map((p) => p.id).slice(0, 1);

    const strategy: SessionStrategy =
      strategyKind === "new"
        ? { kind: "new" }
        : strategyKind === "existing" && existingSessionId
        ? { kind: "existing", session_id: existingSessionId }
        : { kind: "auto" };

    const targets: TargetRoute[] = targetIds.map((peer_id) => ({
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
        <div className="scroll-list">
          {sortedRooms.length === 0 ? (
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
        <div className="chat-header">
          <div>
            <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
              {rooms.find((r) => r.id === selectedRoomId)?.title ||
                fmt(t.rooms.roomFallbackTitle, { id: selectedRoomId })}
            </div>
            <div className="mono" style={{ color: "var(--text-muted)" }}>
              {fmt(
                roomMessages.length === 1
                  ? t.rooms.roomMetaSingular
                  : t.rooms.roomMeta,
                { id: selectedRoomId, count: roomMessages.length }
              )}
            </div>
          </div>
          {paused && (
            <span className="pill red">{t.rooms.killSwitchPill}</span>
          )}
        </div>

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
              <div style={{ maxWidth: 420 }}>
                {t.rooms.emptyDescPrefix}{" "}
                <span className="mono">@antigravity</span>{" "}
                {t.rooms.emptyDescOr}{" "}
                <span className="mono">@dsh</span>{" "}
                {t.rooms.emptyDescSuffix}
              </div>
            </div>
          ) : (
            <>
              {roomMessages.map((msg) => {
                const msgDeliveries = deliveriesByMessage.get(msg.id) ?? [];
                const isHuman = msg.from_peer === "human";
                return (
                  <article
                    key={msg.id}
                    className={`msg-card ${isHuman ? "human" : ""}`}
                  >
                    <div className="msg-head">
                      <div className="msg-sender">
                        <span>{isHuman ? t.rooms.humanSender : msg.from_peer}</span>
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
                  </article>
                );
              })}

              {activeStreams.map((stream) => (
                <article
                  key={`${stream.peer_id}:${stream.session_id}`}
                  className="msg-card streaming"
                >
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
                </article>
              ))}
            </>
          )}
          <div ref={timelineEndRef} />
        </div>

        {/* Composer */}
        <form className="composer" onSubmit={handleSubmit}>
          <div className="composer-toolbar">
            <div className="mention-chips">
              <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.rooms.routeTo}
              </span>
              {peers.map((peer) => {
                const isSelected = parsedMentionTargets.includes(peer.id);
                return (
                  <button
                    key={peer.id}
                    type="button"
                    className={`chip-btn ${isSelected ? "selected" : ""}`}
                    onClick={() => toggleTargetChip(peer.id)}
                  >
                    <span
                      className={`dot ${peer.online ? "green" : "gray"}`}
                    />
                    @{peer.id}
                  </button>
                );
              })}
            </div>

            <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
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

              {strategyKind === "existing" && (
                <select
                  className="select"
                  style={{ padding: "3px 8px", fontSize: "var(--text-xs)", maxWidth: 180 }}
                  value={existingSessionId}
                  onChange={(e) => setExistingSessionId(e.target.value)}
                  aria-label={t.rooms.sessionAria}
                >
                  <option value="">{t.rooms.chooseSession}</option>
                  {availableSessionsForTargets.map((s) => (
                    <option key={`${s.peer_id}:${s.session_id}`} value={s.session_id}>
                      {s.peer_id}: {s.title || s.session_id.slice(0, 12)} ({s.run_state})
                    </option>
                  ))}
                </select>
              )}
            </div>
          </div>

          {sendError && (
            <div style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>{sendError}</div>
          )}

          <div className="composer-row">
            <textarea
              className="composer-textarea"
              placeholder={t.rooms.composerPlaceholder}
              value={content}
              onChange={(e) => setContent(e.target.value)}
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
              disabled={sending || !content.trim()}
            >
              <Send size={14} />
              {sending ? t.rooms.sending : t.rooms.send}
            </button>
          </div>
        </form>
      </section>
    </div>
  );
};
