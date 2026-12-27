import React, { useLayoutEffect, useRef, useMemo, useState } from "react";
import { MessageSquare, RefreshCw, Send, UserPlus } from "lucide-react";
import { api } from "../../api";
import { usePreferences } from "../../PreferencesContext";
import { ModalDialog } from "../ui/Dialog";
import { SelectDropdown, type DropdownOption } from "../Dropdown";
import type { PeerStatusSummary, Room, TargetRoute } from "../../types";
import { SOURCE_TONE, type ShareMemoryPayload } from "./memoryUtils";

type DestMode = "room" | "peer";
type ContentFormat = "digest" | "markdown";

interface SendMemoryDialogProps {
  open: boolean;
  payload: ShareMemoryPayload | null;
  rooms: Room[];
  peers: PeerStatusSummary[];
  onClose: () => void;
  isCurrent: () => boolean;
  onSent: (roomId: string, targetLabel: string) => void;
}

function sameShare(a: ShareMemoryPayload | null, b: ShareMemoryPayload) {
  return a === b || (a !== null &&
    a.sessionId === b.sessionId && a.source === b.source && a.workspace === b.workspace &&
    a.seqRange === b.seqRange && a.title === b.title &&
    a.digestText === b.digestText && a.markdownText === b.markdownText);
}

function hasUniqueTarget(items: readonly { id: string }[], id: string) {
  return Boolean(id.trim()) && items.filter(item => item.id === id).length === 1;
}

export const SendMemoryDialog: React.FC<SendMemoryDialogProps> = ({
  open,
  payload,
  rooms,
  peers,
  onClose,
  isCurrent,
  onSent,
}) => {
  const { t, resolvedLocale } = usePreferences();

  const activeRooms = useMemo(
    () =>
      rooms
        .filter((r) => !r.archived)
        .slice()
        .sort((a, b) => b.updated_at - a.updated_at),
    [rooms]
  );

  const sortedPeers = useMemo(
    () =>
      peers.slice().sort((a, b) => {
        if (a.online !== b.online) return a.online ? -1 : 1;
        return a.display_name.localeCompare(b.display_name);
      }),
    [peers]
  );

  const [destMode, setDestMode] = useState<DestMode>("room");
  const [selectedRoomId, setSelectedRoomId] = useState<string>("");
  const [selectedPeerIds, setSelectedPeerIds] = useState<string[]>([]);
  const [roomTitle, setRoomTitle] = useState<string>("");
  const [contentFormat, setContentFormat] = useState<ContentFormat>("digest");
  const [note, setNote] = useState<string>("");
  const [sending, setSending] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const draft = useRef<ShareMemoryPayload | null>(null);
  const pending = useRef<symbol | null>(null);
  const liveSubmit = useRef<(() => Promise<void>) | null>(null);

  useLayoutEffect(() => {
    if (!open || !payload) {
      draft.current = null;
      pending.current = null;
      setSending(false);
      return;
    }
    if (sameShare(draft.current, payload)) return;
    draft.current = payload;
    pending.current = null;
    setSending(false);
    setErrorMsg(null);
    setNote("");
    setRoomTitle("");
    setDestMode(activeRooms.length > 0 ? "room" : "peer");
    setSelectedRoomId(activeRooms[0]?.id ?? "");
    const firstOnline = sortedPeers.find((p) => p.online) ?? sortedPeers[0];
    setSelectedPeerIds(firstOnline ? [firstOnline.id] : []);
    setContentFormat(payload.markdownText ? "markdown" : "digest");
  }, [activeRooms, open, payload, sortedPeers]);

  const roomOptions: DropdownOption[] = useMemo(
    () =>
      activeRooms.map((r) => ({
        value: r.id,
        label: r.title || r.id.slice(0, 12),
      })),
    [activeRooms]
  );

  const composedContent = useMemo(() => {
    if (!payload) return "";
    const body =
      contentFormat === "markdown" && payload.markdownText
        ? payload.markdownText
        : payload.digestText;
    const header = payload.seqRange
      ? `> Shared memory · \`${payload.source}\` · \`${payload.seqRange}\``
      : `> Shared memory · \`${payload.source}\``;
    const trimmedNote = note.trim();
    return [trimmedNote, header, body].filter(Boolean).join("\n\n").trim();
  }, [contentFormat, note, payload]);

  const togglePeer = (peerId: string) => {
    setSelectedPeerIds((prev) =>
      prev.includes(peerId) ? prev.filter((id) => id !== peerId) : [...prev, peerId]
    );
  };

  const roomMissing = destMode === "room" && !hasUniqueTarget(activeRooms, selectedRoomId);
  const missingPeers = selectedPeerIds.filter(id => !hasUniqueTarget(sortedPeers, id));
  const zh = resolvedLocale === "zh-CN";
  const roomWarning = zh ? "所选房间已不可用，请重新选择。"
    : "The selected room is unavailable. Select a room again.";
  const peerWarning = zh ? "所选成员已不可用，请移除后重新选择。"
    : "A selected member is unavailable. Remove them and select again.";
  const targetError = roomMissing
    ? (selectedRoomId ? roomWarning : t.sessiongraph.sendErrorNoRoom)
    : missingPeers.length ? peerWarning
    : !selectedPeerIds.length ? t.sessiongraph.sendErrorNoPeer : null;
  const invalidTarget = () =>
    (destMode === "room" && !hasUniqueTarget(activeRooms, selectedRoomId)) ||
    !selectedPeerIds.length || selectedPeerIds.some(id => !hasUniqueTarget(sortedPeers, id));

  const handleSubmit = async () => {
    // A retained click handler must never submit an earlier selection or draft.
    if (liveSubmit.current !== handleSubmit || !open || !isCurrent() || !payload ||
        pending.current || sending || invalidTarget()) return;
    const request = Symbol();
    pending.current = request;
    const current = () => pending.current === request && liveSubmit.current !== null && isCurrent();
    setErrorMsg(null);

    const targets: TargetRoute[] = selectedPeerIds.map((peer_id) => ({
      peer_id,
      session_strategy: { kind: "auto" },
    }));

    setSending(true);
    try {
      if (destMode === "room") {
        const res = await api.sendRoomMessage(selectedRoomId, {
          from_peer: "human",
          targets,
          content: composedContent,
        });
        if (!current()) return;
        const room = activeRooms.find((r) => r.id === selectedRoomId);
        onSent(res.room_id || selectedRoomId, room?.title || selectedRoomId.slice(0, 12));
      } else {
        const res = await api.sendMessage({
          from_peer: "human",
          room_title: roomTitle.trim() || `Memory: ${payload.title.slice(0, 48)}`,
          targets,
          content: composedContent,
        });
        if (!current()) return;
        const peerNames = selectedPeerIds
          .map((id) => sortedPeers.find((p) => p.id === id)?.display_name || id)
          .join(", ");
        onSent(res.room_id, peerNames);
      }
      onClose();
    } catch (err) {
      if (current()) setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      if (pending.current === request) {
        if (current()) setSending(false);
        pending.current = null;
      }
    }
  };

  useLayoutEffect(() => {
    liveSubmit.current = handleSubmit;
    return () => { liveSubmit.current = null; };
  });

  const sourceTone = payload ? SOURCE_TONE[payload.source] ?? "slate" : "slate";
  const hasMarkdown = Boolean(payload?.markdownText);

  return (
    <ModalDialog
      open={open}
      onOpenChange={(next) => {
        if (!next && !sending) onClose();
      }}
      title={
        <div className="gm-send-title">
          <Send size={15} />
          <span>{t.sessiongraph.sendDialogTitle}</span>
        </div>
      }
      closeLabel={t.sessiongraph.sendCloseBtn}
      disableClose={sending}
      panelClassName="gm-send-modal"
      footer={
        <>
          <button
            type="button"
            className="btn"
            disabled={sending}
            onClick={onClose}
          >
            {t.sessiongraph.cancelBtn}
          </button>
          <button
            type="button"
            className="btn btn-primary"
            disabled={sending || !payload || invalidTarget()}
            onClick={() => void handleSubmit()}
          >
            {sending ? <RefreshCw size={13} className="spin" /> : <Send size={13} />}
            <span>{sending ? t.sessiongraph.sendingBtn : t.sessiongraph.sendSubmitBtn}</span>
          </button>
        </>
      }
    >
      {payload && (
        <div className="gm-send-body">
          {/* Source Summary Strip */}
          <div className="gm-send-source-card">
            <span className={`pill ${sourceTone}`}>{payload.source}</span>
            <span className="gm-send-source-title">{payload.title}</span>
            {payload.seqRange && (
              <span className="gm-anchor-pill mono">{payload.seqRange}</span>
            )}
          </div>

          {/* Destination Mode */}
          <div className="gm-send-field">
            <div className="gm-mode-seg gm-send-mode-seg" role="group">
              <button
                type="button"
                className={`gm-mode-btn ${destMode === "room" ? "active" : ""}`}
                onClick={() => setDestMode("room")}
              >
                <MessageSquare size={13} />
                <span>{t.sessiongraph.sendModeRoom}</span>
              </button>
              <button
                type="button"
                className={`gm-mode-btn ${destMode === "peer" ? "active" : ""}`}
                onClick={() => setDestMode("peer")}
              >
                <UserPlus size={13} />
                <span>{t.sessiongraph.sendModePeer}</span>
              </button>
            </div>
          </div>

          {/* Existing Room Picker */}
          {destMode === "room" && (
            <div className="gm-send-field">
              <label className="gm-send-label">{t.sessiongraph.sendSelectRoomLabel}</label>
              {activeRooms.length > 0 ? (
                <SelectDropdown
                value={roomMissing ? "" : selectedRoomId}
                placeholder={selectedRoomId && roomMissing ? roomWarning : t.sessiongraph.sendSelectRoomLabel}
                  options={roomOptions}
                  onChange={setSelectedRoomId}
                  ariaLabel={t.sessiongraph.sendSelectRoomLabel}
                  minWidth={260}
                />
              ) : (
                <div className="gm-send-hint">{t.sessiongraph.sendNoRoomsHint}</div>
              )}
            </div>
          )}

          {/* Optional New Room Title */}
          {destMode === "peer" && (
            <div className="gm-send-field">
              <label className="gm-send-label">{t.sessiongraph.sendRoomTitleLabel}</label>
              <input
                type="text"
                className="gm-send-input"
                value={roomTitle}
                onChange={(e) => setRoomTitle(e.target.value)}
                placeholder={t.sessiongraph.sendRoomTitlePlaceholder}
              />
            </div>
          )}

          {/* Peer Target Selection */}
          <div className="gm-send-field">
            <label className="gm-send-label">{t.sessiongraph.sendSelectPeersLabel}</label>
            {sortedPeers.length === 0 ? (
              <div className="gm-send-hint">{t.sessiongraph.sendNoPeersHint}</div>
            ) : (
              <div className="gm-send-peer-list">
                {sortedPeers.map((peer) => {
                  const active = selectedPeerIds.includes(peer.id);
                  return (
                    <button
                      key={peer.id}
                      type="button"
                      className={`gm-send-peer-chip ${active ? "active" : ""} ${
                        peer.online ? "online" : "offline"
                      }`}
                      onClick={() => togglePeer(peer.id)}
                    >
                      <span
                        className={`gm-peer-dot ${peer.online ? "online" : "offline"}`}
                      />
                      <span>{peer.display_name || peer.id}</span>
                      <span className="gm-peer-state">
                        {peer.online
                          ? t.sessiongraph.sendOnlineBadge
                          : t.sessiongraph.sendOfflineBadge}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>

          {/* Format Selection */}
          {hasMarkdown && (
            <div className="gm-send-field">
              <label className="gm-send-label">{t.sessiongraph.sendContentFormatLabel}</label>
              <div className="gm-time-pills" role="group">
                <button
                  type="button"
                  className={`gm-time-pill ${contentFormat === "digest" ? "active" : ""}`}
                  onClick={() => setContentFormat("digest")}
                >
                  {t.sessiongraph.sendFormatDigest}
                </button>
                <button
                  type="button"
                  className={`gm-time-pill ${contentFormat === "markdown" ? "active" : ""}`}
                  onClick={() => setContentFormat("markdown")}
                >
                  {t.sessiongraph.sendFormatMarkdown}
                </button>
              </div>
            </div>
          )}

          {/* Optional Note */}
          <div className="gm-send-field">
            <label className="gm-send-label">{t.sessiongraph.sendNoteLabel}</label>
            <textarea
              className="gm-send-textarea"
              rows={2}
              value={note}
              onChange={(e) => setNote(e.target.value)}
              placeholder={t.sessiongraph.sendNotePlaceholder}
            />
          </div>

          {/* Preview */}
          <div className="gm-send-field">
            <label className="gm-send-label">{t.sessiongraph.sendPreviewLabel}</label>
            <pre className="gm-send-preview mono">{composedContent}</pre>
          </div>

          {targetError && (
            <div className="gm-notice-bar error" role="alert">
              {targetError}
              {missingPeers.map(id => (
                <button type="button" key={id} onClick={() => togglePeer(id)}>
                  {zh ? "移除" : "Remove"} {id}
                </button>
              ))}
            </div>
          )}
          {errorMsg && <div className="gm-notice-bar error" role="alert">{errorMsg}</div>}
        </div>
      )}
    </ModalDialog>
  );
};
