import React, { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { MessageSquare, RefreshCw, Send, UserPlus } from "lucide-react";
import { fmt } from "../../i18n";
import { api } from "../../api";
import { usePreferences } from "../../PreferencesContext";
import { ModalDialog } from "../ui/Dialog";
import { SelectDropdown, type DropdownOption } from "../Dropdown";
import type { PeerStatusSummary, Room, SessionRef, SessionStrategy, TargetRoute } from "../../types";
import { SOURCE_TONE, type ShareMemoryPayload } from "./memoryUtils";

type DestMode = "room" | "peer";
type ContentFormat = "digest" | "markdown";
type StrategyKind = "auto" | "new" | "existing";

export const MEMORY_MESSAGE_MAX_BYTES = 65_536;

export interface TextMetrics {
  chars: number;
  bytes: number;
}

export function getTextMetrics(value: string): TextMetrics {
  return {
    chars: Array.from(value).length,
    bytes: new TextEncoder().encode(value).byteLength,
  };
}

export function buildSessionStrategy(
  kind: StrategyKind,
  cwd: string,
  title: string,
  sessionId: string
): SessionStrategy {
  if (kind === "new") {
    const strategy: { kind: "new"; cwd?: string; title?: string } = { kind: "new" };
    if (cwd.trim()) strategy.cwd = cwd.trim();
    if (title.trim()) strategy.title = title.trim();
    return strategy;
  }
  if (kind === "existing") return { kind: "existing", session_id: sessionId.trim() };
  return { kind: "auto" };
}

interface SendMemoryDialogProps {
  open: boolean;
  online?: boolean;
  roomsLoading?: boolean;
  roomsError?: string | null;
  peersLoading?: boolean;
  peersError?: string | null;
  existingSessions?: readonly SessionRef[];
  payload: ShareMemoryPayload | null;
  rooms: Room[];
  peers: PeerStatusSummary[];
  onClose: () => void;
  onSent: (roomId: string, targetLabel: string) => void;
}

export const SendMemoryDialog: React.FC<SendMemoryDialogProps> = ({
  open,
  online = true, roomsLoading, roomsError, peersLoading, peersError, existingSessions,
  payload,
  rooms,
  peers,
  onClose,
  onSent,
}) => {
  const { t } = usePreferences();
  const labels = t.sessiongraph.sendMemory;
  const initialPayload = useRef<ShareMemoryPayload | null>(null);
  const id = useId();
  const cancelButton = useRef<HTMLButtonElement>(null);
  const controllerRef = useRef<AbortController | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const sessionLoadRef = useRef<AbortController | null>(null);

  const activeRooms = useMemo(
    () =>
      rooms
        .filter((room) => !room.archived)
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
  const [strategyKind, setStrategyKind] = useState<StrategyKind>("auto");
  const [sessionCwd, setSessionCwd] = useState<string>("");
  const [sessionTitle, setSessionTitle] = useState<string>("");
  const [existingSessionId, setExistingSessionId] = useState<string>("");
  const [sessions, setSessions] = useState<Awaited<ReturnType<typeof api.listPeerSessions>>>([]);
  const [sessionLoading, setSessionLoading] = useState(false);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [sessionLoadAttempt, setSessionLoadAttempt] = useState(0);
  const [sending, setSending] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const clearSubmitTimer = () => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  };

  const abortSubmit = (resetSending: boolean) => {
    controllerRef.current?.abort();
    controllerRef.current = null;
    clearSubmitTimer();
    if (resetSending) setSending(false);
  };

  useLayoutEffect(() => {
    if (!open || !payload) {
      initialPayload.current = null;
      abortSubmit(true);
      return;
    }
    // Roster snapshots and reconnects must never reset a draft.
    const prev = initialPayload.current;
    if (prev && prev.source === payload.source && prev.sessionId === payload.sessionId &&
        prev.workspace === payload.workspace && prev.seqRange === payload.seqRange &&
        prev.title === payload.title && prev.digestText === payload.digestText &&
        prev.markdownText === payload.markdownText) return;
    abortSubmit(true);
    initialPayload.current = payload;
    setErrorMsg(null);
    setNote("");
    setRoomTitle("");
    setDestMode(activeRooms.length > 0 ? "room" : "peer");
    setSelectedRoomId(activeRooms[0]?.id ?? "");
    const firstOnline = sortedPeers.find((peer) => peer.online) ?? sortedPeers[0];
    setSelectedPeerIds(firstOnline ? [firstOnline.id] : []);
    setContentFormat(payload.markdownText ? "markdown" : "digest");
    setStrategyKind("auto");
    setSessionCwd("");
    setSessionTitle("");
    setExistingSessionId("");
    setSessions([]);
    setSessionError(null);
  }, [activeRooms, open, payload, sortedPeers]);

  useLayoutEffect(() => {
    if (!open || !online) abortSubmit(true);
    return () => {
      controllerRef.current?.abort();
      controllerRef.current = null;
      clearSubmitTimer();
      sessionLoadRef.current?.abort();
      sessionLoadRef.current = null;
    };
  }, [open, online]);

  // Keep missing recipients visible and block partial sends until the roster
  // recovers or the user explicitly removes them.
  const missingPeers = selectedPeerIds.filter(id => !sortedPeers.some(peer => peer.id === id));
  useLayoutEffect(() => {
    sessionLoadRef.current?.abort();
    sessionLoadRef.current = null;
    setSessionLoading(false);
    setSessionError(null);
    setSessions([]);

    if (!online || !open || peersLoading || peersError || missingPeers.length ||
        strategyKind !== "existing" || selectedPeerIds.length !== 1) return;

    const peerId = selectedPeerIds[0];
    const known = existingSessions?.filter(session => session.peer_id === peerId);
    if (known?.length) {
      setSessions(known);
      return;
    }
    const controller = new AbortController();
    sessionLoadRef.current = controller;
    setSessionLoading(true);
    void api.listPeerSessions(peerId, undefined, { signal: controller.signal })
      .then((result) => {
        if (controller.signal.aborted) return;
        const matches = result.filter(session => session.peer_id === peerId);
        setSessions(matches);
        if (matches.length === 1) setExistingSessionId(current => current.trim() ? current : matches[0].session_id);
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        setSessionError(error instanceof Error ? error.message : typeof error === "string" ? error : "");
      })
      .finally(() => {
        if (sessionLoadRef.current === controller) {
          sessionLoadRef.current = null;
          setSessionLoading(false);
        }
      });

    return () => controller.abort();
    // The attempt counter intentionally reruns the same request for Retry.
  }, [open, online, peersLoading, peersError, missingPeers.length, existingSessions, selectedPeerIds, sessionLoadAttempt, strategyKind]);

  const roomOptions: DropdownOption[] = useMemo(
    () =>
      activeRooms.map((room) => ({
        value: room.id,
        label: room.title || room.id.slice(0, 12),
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
      ? `> ${labels.shared} · \`${payload.source}\` · \`${payload.seqRange}\``
      : `> ${labels.shared} · \`${payload.source}\``;
    const trimmedNote = note.trim();
    return [trimmedNote, header, body].filter(Boolean).join("\n\n").trim();
  }, [contentFormat, note, payload, labels.shared]);

  const metrics = useMemo(() => getTextMetrics(composedContent), [composedContent]);
  const overLimit = metrics.bytes > MEMORY_MESSAGE_MAX_BYTES;
  const selectedOffline = sortedPeers.some(peer => !peer.online && selectedPeerIds.includes(peer.id));
  const hasMarkdown = Boolean(payload?.markdownText);

  const loading = peersLoading || (destMode === "room" && roomsLoading);
  const loadError = peersError || (destMode === "room" && roomsError);
  const missingRoom = destMode === "room" && !activeRooms.some(room => room.id === selectedRoomId);
  const unavailable = !online || !!loading || !!loadError || !selectedPeerIds.length ||
    missingRoom || missingPeers.length > 0;

  const togglePeer = (peerId: string) => {
    cancelSessionLoad();
    setErrorMsg(null);
    setExistingSessionId("");
    setSelectedPeerIds((current) =>
      current.includes(peerId)
        ? current.filter((idValue) => idValue !== peerId)
        : [...current, peerId]
    );
  };

  const cancelAndClose = () => {
    abortSubmit(true);
    sessionLoadRef.current?.abort();
    sessionLoadRef.current = null;
    onClose();
  };

  const cancelSessionLoad = () => {
    sessionLoadRef.current?.abort();
    sessionLoadRef.current = null;
    setSessionLoading(false);
  };

  const handleSubmit = async () => {
    if (!payload || sending || controllerRef.current || unavailable) return;
    setErrorMsg(null);

    if (overLimit) {
      setErrorMsg(labels.overLimit);
      return;
    }
    if (destMode === "room" && !selectedRoomId) {
      setErrorMsg(t.sessiongraph.sendErrorNoRoom);
      return;
    }
    if (selectedPeerIds.length === 0) {
      setErrorMsg(t.sessiongraph.sendErrorNoPeer);
      return;
    }
    if (strategyKind === "existing" && selectedPeerIds.length !== 1) {
      setErrorMsg(labels.onePeer);
      return;
    }
    if (strategyKind === "existing" && !existingSessionId.trim()) {
      setErrorMsg(labels.requireSession);
      document.getElementById(sessionId)?.focus();
      return;
    }

    const sessionStrategy = buildSessionStrategy(
      strategyKind,
      sessionCwd,
      sessionTitle,
      existingSessionId
    );
    const targets: TargetRoute[] = selectedPeerIds.map((peer_id) => ({
      peer_id,
      session_strategy: sessionStrategy,
    }));
    const controller = new AbortController();
    controllerRef.current = controller;
    timerRef.current = setTimeout(() => {
      if (controllerRef.current !== controller) return;
      abortSubmit(true);
      setErrorMsg(labels.timeout);
    }, 30_000);
    // Keep keyboard focus inside the dialog when the submit button becomes disabled.
    cancelButton.current?.focus({ preventScroll: true });
    setSending(true);

    try {
      if (destMode === "room") {
        const res = await api.sendRoomMessage(selectedRoomId, {
          from_peer: "human",
          targets,
          content: composedContent,
        }, { signal: controller.signal });
        if (controllerRef.current !== controller) return;
        if (res?.room_id !== selectedRoomId) throw new Error(labels.chooseTarget);
        const room = activeRooms.find((item) => item.id === selectedRoomId);
        onSent(res.room_id, room?.title || selectedRoomId.slice(0, 12));
      } else {
        const res = await api.sendMessage({
          from_peer: "human",
          room_title: roomTitle.trim() || `${labels.roomPrefix}: ${payload.title.slice(0, 48)}`,
          targets,
          content: composedContent,
        }, { signal: controller.signal });
        if (controllerRef.current !== controller) return;
        if (!res.room_id?.trim()) throw new Error(labels.chooseTarget);
        const peerNames = selectedPeerIds
          .map((peerId) => sortedPeers.find((peer) => peer.id === peerId)?.display_name || peerId)
          .join(", ");
        onSent(res.room_id, peerNames);
      }
      onClose();
    } catch (error: unknown) {
      if (controllerRef.current === controller) {
        setErrorMsg(fmt(labels.error, { error: (error instanceof Error ? error.message : typeof error === "string" ? error : "") || "—" }));
      }
    } finally {
      const isCurrentSubmission = controllerRef.current === controller;
      if (isCurrentSubmission) {
        controllerRef.current = null;
        clearSubmitTimer();
        setSending(false);
      }
    }
  };

  const sourceTone = payload ? SOURCE_TONE[payload.source] ?? "slate" : "slate";
  const roomModeId = `${id}-room-mode`;
  const peerModeId = `${id}-peer-mode`;
  const roomId = `${id}-room`;
  const peerGroupId = `${id}-peers`;
  const strategyGroupId = `${id}-strategy`;
  const cwdId = `${id}-cwd`;
  const sessionTitleId = `${id}-session-title`;
  const sessionId = `${id}-session-id`;
  const formatGroupId = `${id}-format`;
  const noteId = `${id}-note`;
  const invalidSession = strategyKind === "existing" && !existingSessionId.trim();
  const sessionHintId = id + "-session-hint";
  const errorId = id + "-error";
  const limitId = id + "-limit";
  const chooseSession = (value: string) => {
    setExistingSessionId(value);
    if (errorMsg === labels.requireSession) setErrorMsg(null);
  };
  const previewId = `${id}-preview`;

  return (
    <ModalDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) cancelAndClose();
      }}
      title={
        <div className="gm-send-title">
          <Send size={15} />
          <span>{t.sessiongraph.sendDialogTitle}</span>
        </div>
      }
      closeLabel={t.sessiongraph.sendCloseBtn}
      disableClose={false}
      panelClassName="gm-send-modal"
      footer={
        <>
          <button ref={cancelButton} type="button" className="btn" onClick={cancelAndClose}>
            {t.sessiongraph.cancelBtn}
          </button>
          <button
            type="button"
            className="btn btn-primary"
            aria-busy={sending}
            disabled={sending || !payload || overLimit || unavailable}
            onClick={() => void handleSubmit()}
          >
            {sending ? <RefreshCw size={13} className="spin" /> : <Send size={13} />}
            <span>{sending ? t.sessiongraph.sendingBtn : t.sessiongraph.sendSubmitBtn}</span>
          </button>
        </>
      }
    >
      {payload && (
        <div className="gm-send-body" inert={sending}>
          {!online ? <div className="gm-send-hint" role="status">{labels.offline}</div>
            : loadError ? <div className="gm-notice-bar error" role="alert">{fmt(labels.loadError, { error: loadError })}</div>
            : loading ? <div className="gm-send-hint" role="status">{labels.loading}</div> : null}
          <div className="gm-send-source-card">
            <span className={`pill ${sourceTone}`} title={payload.source}>{payload.source}</span>
            <span className="gm-send-source-title">{payload.title}</span>
            {payload.seqRange && <span className="gm-anchor-pill mono">{payload.seqRange}</span>}
          </div>

          <div className="gm-send-field">
            <div className="gm-mode-seg gm-send-mode-seg" role="group" aria-label={labels.destination}>
              <button
                id={roomModeId}
                type="button"
                className={`gm-mode-btn ${destMode === "room" ? "active" : ""}`}
                aria-pressed={destMode === "room"}
                onClick={() => setDestMode("room")}
              >
                <MessageSquare size={13} />
                <span>{t.sessiongraph.sendModeRoom}</span>
              </button>
              <button
                id={peerModeId}
                type="button"
                className={`gm-mode-btn ${destMode === "peer" ? "active" : ""}`}
                aria-pressed={destMode === "peer"}
                onClick={() => setDestMode("peer")}
              >
                <UserPlus size={13} />
                <span>{t.sessiongraph.sendModePeer}</span>
              </button>
            </div>
          </div>

          {destMode === "room" && (
            <div className="gm-send-field">
              <label className="gm-send-label" htmlFor={activeRooms.length ? roomId : undefined}>{t.sessiongraph.sendSelectRoomLabel}</label>
              {activeRooms.length > 0 ? (
                <SelectDropdown
                  id={roomId}
                  value={missingRoom ? "" : selectedRoomId}
                  options={roomOptions}
                  onChange={setSelectedRoomId}
                  ariaLabel={t.sessiongraph.sendSelectRoomLabel}
                  minWidth={260}
                />
              ) : (
                <div id={roomId} className="gm-send-hint">{t.sessiongraph.sendNoRoomsHint}</div>
              )}
              {missingRoom && selectedRoomId && <div role="status">{labels.chooseTarget} · {selectedRoomId}</div>}
            </div>
          )}

          {destMode === "peer" && (
            <div className="gm-send-field">
              <label className="gm-send-label" htmlFor={`${id}-room-title`}>{t.sessiongraph.sendRoomTitleLabel}</label>
              <input
                id={`${id}-room-title`}
                type="text"
                className="gm-send-input"
                value={roomTitle}
                onChange={(event) => setRoomTitle(event.target.value)}
                placeholder={t.sessiongraph.sendRoomTitlePlaceholder}
              />
            </div>
          )}

          <div className="gm-send-field">
            <span className="gm-send-label" id={peerGroupId + "-label"}>{t.sessiongraph.sendSelectPeersLabel}</span>
            {sortedPeers.length === 0 ? (
              <div id={peerGroupId} className="gm-send-hint">{t.sessiongraph.sendNoPeersHint}</div>
            ) : (
              <div id={peerGroupId} className="gm-send-peer-list" role="group" aria-labelledby={peerGroupId + "-label"}>
                {sortedPeers.map((peer) => {
                  const active = selectedPeerIds.includes(peer.id);
                  return (
                    <button
                      key={peer.id}
                      type="button"
                      className={`gm-send-peer-chip ${active ? "active" : ""} ${peer.online ? "online" : "offline"}`}
                      aria-pressed={active}
                      onClick={() => togglePeer(peer.id)}
                    >
                      <span className={`gm-peer-dot ${peer.online ? "online" : "offline"}`} />
                      <span title={peer.display_name || peer.id}>{peer.display_name || peer.id}</span>
                      <span className="gm-peer-state">
                        {peer.online ? t.sessiongraph.sendOnlineBadge : t.sessiongraph.sendOfflineBadge}
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
            {missingPeers.length > 0 && (
              <div className="gm-send-hint" role="status">
                {labels.chooseTarget}
                {missingPeers.map(peerId => (
                  <button key={peerId} type="button" className="gm-send-peer-chip active"
                    aria-pressed="true" onClick={() => togglePeer(peerId)}>{peerId} ×</button>
                ))}
              </div>
            )}
            {selectedOffline && (
              <div className="gm-send-hint" role="status" aria-live="polite">
                {labels.queued}
              </div>
            )}
          </div>

          <div className="gm-send-field">
            <span className="gm-send-label" id={strategyGroupId + "-label"}>{labels.strategyLabel}</span>
            <div id={strategyGroupId} className="gm-time-pills" role="group" aria-labelledby={strategyGroupId + "-label"}>
              {(["auto", "new", "existing"] as const).map((kind) => (
                <button
                  key={kind}
                  type="button"
                  className={`gm-time-pill ${strategyKind === kind ? "active" : ""}`}
                  aria-pressed={strategyKind === kind}
                  onClick={() => { setErrorMsg(null); setStrategyKind(kind); }}
                >
                  {labels.strategy[kind]}
                </button>
              ))}
            </div>
          </div>

          {strategyKind === "new" && (
            <>
              <div className="gm-send-field">
                <label className="gm-send-label" htmlFor={cwdId}>{labels.workspace}</label>
                <input id={cwdId} type="text" className="gm-send-input" value={sessionCwd} onChange={(event) => setSessionCwd(event.target.value)} />
              </div>
              <div className="gm-send-field">
                <label className="gm-send-label" htmlFor={sessionTitleId}>{labels.sessionTitle}</label>
                <input id={sessionTitleId} type="text" className="gm-send-input" value={sessionTitle} onChange={(event) => setSessionTitle(event.target.value)} />
              </div>
            </>
          )}

          {strategyKind === "existing" && (
            <div className="gm-send-field">
              <label className="gm-send-label" htmlFor={sessionId}>{labels.sessionId}</label>
              {selectedPeerIds.length !== 1 ? (
                <div id={sessionHintId} className="gm-send-hint" role="alert">{labels.onePeer}</div>
              ) : sessionLoading ? (
                <div className="gm-send-hint" role="status" aria-live="polite">
                  {labels.loadingSessions} <button type="button" className="btn" onClick={cancelSessionLoad}>{labels.cancel}</button>
                </div>
              ) : sessionError !== null ? (
                <div id={sessionHintId} className="gm-send-hint" role="alert">
                  {labels.sessionError}{sessionError && " · " + sessionError}{" "}
                  <button type="button" className="btn" onClick={() => setSessionLoadAttempt((attempt) => attempt + 1)}>{labels.retry}</button>
                </div>
              ) : sessions.length === 0 ? (
                <div className="gm-send-hint" role="status" aria-live="polite">{labels.emptySessions}</div>
              ) : null}
              <input
                id={sessionId}
                type="text"
                className="gm-send-input"
                value={existingSessionId}
                onChange={(event) => chooseSession(event.target.value)}
                placeholder={labels.sessionId}
                required aria-invalid={invalidSession}
                aria-describedby={errorMsg === labels.requireSession ? errorId
                  : selectedPeerIds.length !== 1 || sessionError !== null ? sessionHintId : undefined}
              />
              {sessions.length > 0 && (
                <SelectDropdown
                  id={`${sessionId}-picker`}
                  value={existingSessionId}
                  options={sessions.map((session) => ({
                    value: session.session_id,
                    label: session.title || session.session_id,
                    description: session.workspace_path || undefined,
                  }))}
                  onChange={chooseSession}
                  ariaLabel={labels.sessionPicker}
                  minWidth={260}
                />
              )}
            </div>
          )}

          {hasMarkdown && (
            <div className="gm-send-field">
              <span className="gm-send-label" id={formatGroupId + "-label"}>{t.sessiongraph.sendContentFormatLabel}</span>
              <div id={formatGroupId} className="gm-time-pills" role="group" aria-labelledby={formatGroupId + "-label"}>
                <button type="button" className={`gm-time-pill ${contentFormat === "digest" ? "active" : ""}`} aria-pressed={contentFormat === "digest"} onClick={() => setContentFormat("digest")}>
                  {t.sessiongraph.sendFormatDigest}
                </button>
                <button type="button" className={`gm-time-pill ${contentFormat === "markdown" ? "active" : ""}`} aria-pressed={contentFormat === "markdown"} onClick={() => setContentFormat("markdown")}>
                  {t.sessiongraph.sendFormatMarkdown}
                </button>
              </div>
            </div>
          )}

          <div className="gm-send-field">
            <label className="gm-send-label" htmlFor={noteId}>{t.sessiongraph.sendNoteLabel}</label>
            <textarea id={noteId} className="gm-send-textarea" rows={2}
              aria-invalid={overLimit} aria-describedby={overLimit ? limitId : undefined}
              value={note} onChange={(event) => setNote(event.target.value)} placeholder={t.sessiongraph.sendNotePlaceholder} />
          </div>

          <div className="gm-send-field">
            <span className="gm-send-label" id={previewId + "-label"}>{t.sessiongraph.sendPreviewLabel}</span>
            <pre id={previewId} role="region" aria-labelledby={previewId + "-label"} tabIndex={0} className="gm-send-preview mono">{composedContent}</pre>
            <div className="gm-send-hint" role="status" aria-live="polite">
              {fmt(labels.characters, { chars: metrics.chars })} · {fmt(labels.bytes, { bytes: metrics.bytes })}
            </div>
            {overLimit && <div id={limitId} className="gm-notice-bar error" role="alert">{labels.overLimit}</div>}
          </div>

          {errorMsg && <div id={errorId} className="gm-notice-bar error" role="alert">{errorMsg}</div>}
        </div>
      )}
    </ModalDialog>
  );
};
