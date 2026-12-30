import { useEffect, useId, useMemo, useRef, useState, type ChangeEvent, type KeyboardEvent, type SyntheticEvent } from "react";
import { X } from "lucide-react";
import { Button, IconButton } from "../../../components/ui";
import { getMessages } from "../../../i18n";
import { useSettingsCenter } from "../../../app/SettingsCenter";
import { useModuleActive } from "../../modules";
import { getComposerMessages, type ComposerLocale } from "./messages";
import {
  buildTargetRoutes,
  suggestedWorktreeName,
  clearAtMentions,
  collectWorkspaceCandidates,
  getAtAutocompleteTokenAtCursor,
  parseAtMentions,
  resolveAutocompleteKeyAction,
  resolveTargets,
  shouldSendOnKeyDown,
  type ChatMessage,
  type ComposerKeyDownInput,
  type ComposerPeer,
  type ComposerRoom,
  type ComposerSendPayload,
  type ComposerSession,
  type CreateWorktreePayload,
  type CreateWorktreeResult,
  type SessionStrategy,
} from "./model";
import styles from "./Composer.module.css";

export interface RoomComposerProps {
  peers: readonly ComposerPeer[];
  room: ComposerRoom;
  sessions?: readonly ComposerSession[];
  onSend: (payload: ComposerSendPayload) => void | Promise<void>;
  onCreateWorktree?: (payload: CreateWorktreePayload) => void | Promise<CreateWorktreeResult | void>;
  replyTo?: ChatMessage | null;
  onCancelReply?: () => void;
  locale?: ComposerLocale;
  value?: string;
  defaultValue?: string;
  onDraftChange?: (value: string) => void;
  disabled?: boolean;
  busy?: boolean;
  error?: string | null;
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error && error.message.trim() ? error.message : fallback;
}

function peerLabel(peer: ComposerPeer | undefined, peerId: string) {
  return peer?.display_name?.trim() || peerId;
}

function compactMessage(content: string) {
  const singleLine = content.replace(/\s+/g, " ").trim();
  return singleLine.length > 160 ? singleLine.slice(0, 157) + "…" : singleLine;
}

function strategyLabel(strategy: SessionStrategy, messages: ReturnType<typeof getComposerMessages>) {
  if (strategy.kind === "existing") return messages.strategyExisting;
  if (strategy.kind === "new") return messages.strategyNew;
  return messages.strategyAuto;
}

function safeIdPart(value: string) {
  return value.replace(/[^A-Za-z0-9_-]+/g, "-") || "item";
}

export function RoomComposer({
  peers,
  room,
  sessions = [],
  onSend,
  onCreateWorktree,
  replyTo,
  onCancelReply,
  locale = "en",
  value,
  defaultValue = "",
  onDraftChange,
  disabled = false,
  busy = false,
  error,
}: RoomComposerProps) {
  const messages = getComposerMessages(locale);
  const modMsg = getMessages(locale === "zh" ? "zh-CN" : "en").modules;
  const { openSettings } = useSettingsCenter();
  const worktreeModuleActive = useModuleActive("worktree");
  const instanceId = safeIdPart(useId());
  const controlled = value !== undefined;
  const [internalDraft, setInternalDraft] = useState(defaultValue);
  const [cursorOffset, setCursorOffset] = useState(controlled ? value.length : defaultValue.length);
  const [overrides, setOverrides] = useState<Record<string, SessionStrategy>>({});
  const [modelOverrides, setModelOverrides] = useState<Record<string, string>>({});
  const [autocompleteOpen, setAutocompleteOpen] = useState(false);
  const [highlightedIndex, setHighlightedIndex] = useState(0);
  const [sending, setSending] = useState(false);
  const [creatingWorktree, setCreatingWorktree] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const creatingWorktreeRef = useRef(false);
  const workspaceListId = `${instanceId}-workspaces`;
  const autocompleteId = `${instanceId}-autocomplete`;
  const draft = value ?? internalDraft;
  const roomMembers = room.members ?? peers.map(peer => peer.id);
  const workspaceCandidates = useMemo(() => collectWorkspaceCandidates(sessions), [sessions]);
  const mentionedPeerIds = useMemo(() => parseAtMentions(draft, peers), [draft, peers]);
  const targetPeerIds = useMemo(
    () => resolveTargets(draft, roomMembers, peers),
    [draft, peers, roomMembers],
  );
  const defaultRoutes = useMemo(
    () => buildTargetRoutes(targetPeerIds, room),
    [room, targetPeerIds],
  );
  const token = useMemo(
    () => getAtAutocompleteTokenAtCursor(draft, cursorOffset),
    [cursorOffset, draft],
  );
  const autocompleteSuggestions = useMemo(() => {
    if (!token) return [];
    const query = token.query.toLocaleLowerCase();
    return peers.filter(peer => {
      const values = [peer.id, peer.display_name, ...(peer.aliases ?? [])];
      return peer.id.toLocaleLowerCase() !== "human"
        && values.some(valuePart => valuePart.toLocaleLowerCase().includes(query));
    });
  }, [peers, token]);
  const peerMap = useMemo(() => new Map(peers.map(peer => [peer.id, peer])), [peers]);
  const displayError = actionError ?? error;
  const sendingNow = sending || busy;
  const actionBusy = sendingNow || creatingWorktree !== null;
  const canSend = draft.trim().length > 0 && targetPeerIds.length > 0 && !disabled && !actionBusy;
  const highlightedSuggestion = autocompleteSuggestions[highlightedIndex];
  const highlightedOptionId = highlightedSuggestion
    ? `${autocompleteId}-option-${safeIdPart(highlightedSuggestion.id)}-${highlightedIndex}`
    : undefined;

  useEffect(() => {
    setOverrides({});
    setModelOverrides({});
    setActionError(null);
    setAutocompleteOpen(false);
    setHighlightedIndex(0);
    setCursorOffset(0);
  }, [room.id]);

  function setDraft(next: string) {
    if (!controlled) setInternalDraft(next);
    onDraftChange?.(next);
    setActionError(null);
  }

  function updateAutocomplete(next: string, nextCursor: number) {
    setCursorOffset(nextCursor);
    setHighlightedIndex(0);
    setAutocompleteOpen(Boolean(getAtAutocompleteTokenAtCursor(next, nextCursor)));
  }

  function onTextChange(event: ChangeEvent<HTMLTextAreaElement>) {
    const next = event.currentTarget.value;
    setDraft(next);
    updateAutocomplete(next, event.currentTarget.selectionStart ?? next.length);
  }

  function onTextPositionChange(event: SyntheticEvent<HTMLTextAreaElement>) {
    const nextCursor = event.currentTarget.selectionStart ?? draft.length;
    updateAutocomplete(draft, nextCursor);
  }

  function selectAutocomplete(peer: ComposerPeer) {
    if (!token) return;
    const suffix = draft.slice(token.end);
    const separator = suffix && /^\s/.test(suffix) ? "" : " ";
    const inserted = "@" + peer.id + separator;
    const next = draft.slice(0, token.start) + inserted + suffix;
    const nextCursor = token.start + inserted.length;
    setDraft(next);
    setCursorOffset(nextCursor);
    setAutocompleteOpen(false);
    setHighlightedIndex(0);
    const focusAndSelect = () => {
      textareaRef.current?.focus();
      textareaRef.current?.setSelectionRange(nextCursor, nextCursor);
    };
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(focusAndSelect);
    else focusAndSelect();
  }

  async function send() {
    if (!canSend || creatingWorktreeRef.current) return;
    // Validate optional per-target model overrides before sending (match backend contract).
    for (const peerId of targetPeerIds) {
      const rawModel = (modelOverrides[peerId] ?? "").trim();
      if (rawModel && (rawModel.startsWith("-") || /[\u0000-\u001f\u007f]/.test(rawModel))) {
        setActionError(
          locale === "zh"
            ? `模型 ID 不能以 "-" 开头或包含控制字符（@${peerId}）。`
            : `Model ID cannot start with "-" or contain control characters (@${peerId}).`,
        );
        return;
      }
    }
    setSending(true);
    setActionError(null);
    try {
      await onSend({
        content: draft,
        targets: buildTargetRoutes(targetPeerIds, room, overrides, modelOverrides),
        ...(replyTo?.id ? { reply_to: replyTo.id } : {}),
      });
      setDraft("");
      setCursorOffset(0);
      setOverrides({});
      setModelOverrides({});
      setAutocompleteOpen(false);
      if (replyTo && onCancelReply) onCancelReply();
    } catch (sendError) {
      setActionError(errorMessage(sendError, messages.sendError));
    } finally {
      setSending(false);
    }
  }

  function onTextKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    const nativeEvent = event.nativeEvent as unknown as ComposerKeyDownInput;
    const keyInput: ComposerKeyDownInput = {
      key: event.key,
      shiftKey: event.shiftKey,
      altKey: event.altKey,
      ctrlKey: event.ctrlKey,
      metaKey: event.metaKey,
      isComposing: nativeEvent.isComposing,
      keyCode: nativeEvent.keyCode ?? event.keyCode,
      repeat: event.repeat,
    };
    const autocompleteAction = resolveAutocompleteKeyAction(
      keyInput,
      Boolean(autocompleteOpen && token),
      autocompleteSuggestions.length > 0,
    );
    if (autocompleteAction === "ignore-composition") return;
    if (autocompleteAction === "move-next") {
      event.preventDefault();
      setHighlightedIndex(index => (index + 1) % autocompleteSuggestions.length);
      return;
    }
    if (autocompleteAction === "move-previous") {
      event.preventDefault();
      setHighlightedIndex(index => (index - 1 + autocompleteSuggestions.length) % autocompleteSuggestions.length);
      return;
    }
    if (autocompleteAction === "select" && token) {
      event.preventDefault();
      selectAutocomplete(autocompleteSuggestions[highlightedIndex] ?? autocompleteSuggestions[0]);
      return;
    }
    if (autocompleteAction === "close") {
      event.preventDefault();
      setAutocompleteOpen(false);
      return;
    }
    if (shouldSendOnKeyDown({
      ...keyInput,
    })) {
      event.preventDefault();
      void send();
    }
  }

  function setStrategy(peerId: string, strategy: SessionStrategy) {
    setOverrides(current => ({ ...current, [peerId]: strategy }));
  }

  function currentStrategy(peerId: string) {
    // Keep the raw draft while editing. Route construction trims it on send.
    if (Object.hasOwn(overrides, peerId)) return overrides[peerId];
    return defaultRoutes.find(route => route.peer_id === peerId)?.session_strategy ?? { kind: "auto" as const };
  }

  async function createWorktree(peerId: string, strategy: Extract<SessionStrategy, { kind: "new" }>) {
    if (!onCreateWorktree || creatingWorktreeRef.current) return;
    creatingWorktreeRef.current = true;
    setCreatingWorktree(peerId);
    setActionError(null);
    try {
      const result = await onCreateWorktree({
        name: suggestedWorktreeName(strategy.title?.trim() || room.title, peerId, room.id),
        room_id: room.id,
        peer_id: peerId,
        cwd: strategy.cwd?.trim() || undefined,
      });
      if (result?.path) {
        setStrategy(peerId, { ...strategy, cwd: result.path });
      }
    } catch (worktreeError) {
      setActionError(errorMessage(worktreeError, messages.sendError));
    } finally {
      creatingWorktreeRef.current = false;
      setCreatingWorktree(null);
    }
  }

  const clearMentions = () => {
    const next = clearAtMentions(draft, peers);
    setDraft(next);
    setCursorOffset(next.length);
    textareaRef.current?.focus();
  };

  return (
    <section className={styles.composer} aria-busy={actionBusy || undefined}>
      <div className={styles.recipientBar} aria-label={messages.recipients}>
        <span className={styles.recipientLabel}>{messages.recipients}</span>
        {mentionedPeerIds.length && targetPeerIds.length ? (
          <>
            <div className={styles.chips}>
              {targetPeerIds.map(peerId => (
                <span className={styles.chip} key={peerId}>{peerLabel(peerMap.get(peerId), peerId)}</span>
              ))}
            </div>
            <span className={styles.recipientHint}>{messages.mentionNarrows}</span>
            <button type="button" className={styles.linkButton} onClick={clearMentions} disabled={disabled || actionBusy}>
              {messages.useAllMembers}
            </button>
          </>
        ) : mentionedPeerIds.length ? (
          <span className={styles.emptyRecipients}>{messages.noRecipients}</span>
        ) : (
          <span className={styles.allMembers}>{messages.allRoomMembers}</span>
        )}
      </div>

      {replyTo && (
        <div className={styles.replyBar}>
          <div className={styles.replyContent}>
            <span className={styles.replyLabel}>{messages.reply} · {peerLabel(peerMap.get(replyTo.from_peer), replyTo.from_peer)}</span>
            <span className={styles.replySnippet}>{compactMessage(replyTo.content)}</span>
          </div>
          {onCancelReply && (
            <IconButton
              variant="ghost"
              aria-label={messages.cancelReply}
              onClick={onCancelReply}
              disabled={disabled || actionBusy}
            >
              <X size={15} aria-hidden="true" />
            </IconButton>
          )}
        </div>
      )}

      <div className={styles.editorWrap}>
        <textarea
          ref={textareaRef}
          className={styles.textarea}
          value={draft}
          onChange={onTextChange}
          onSelect={onTextPositionChange}
          onClick={onTextPositionChange}
          onKeyDown={onTextKeyDown}
          placeholder={messages.placeholder}
          aria-label={messages.placeholder}
          aria-expanded={autocompleteOpen}
          aria-controls={autocompleteOpen ? autocompleteId : undefined}
          aria-activedescendant={autocompleteOpen ? highlightedOptionId : undefined}
          disabled={disabled || actionBusy}
          rows={2}
        />
        {autocompleteOpen && token && (
          <div id={autocompleteId} className={styles.autocomplete} role="listbox" aria-label={messages.autocomplete}>
            {autocompleteSuggestions.length ? autocompleteSuggestions.map((peer, index) => (
              <button
                type="button"
                role="option"
                id={`${autocompleteId}-option-${safeIdPart(peer.id)}-${index}`}
                aria-selected={index === highlightedIndex}
                className={styles.autocompleteOption}
                data-highlighted={index === highlightedIndex || undefined}
                key={peer.id}
                onMouseDown={event => event.preventDefault()}
                onClick={() => selectAutocomplete(peer)}
              >
                <strong>{peer.display_name}</strong>
                <span>@{peer.id}</span>
              </button>
            )) : <div className={styles.autocompleteEmpty}>{messages.noMatches}</div>}
          </div>
        )}
      </div>

      {targetPeerIds.length > 0 && (
        <details className={styles.advancedGroup} aria-label={messages.advanced}>
          <summary className={styles.optionsToggle}>
            <span>{messages.advanced}</span>
            <span className={styles.strategySummary}>
              {targetPeerIds.length} · {locale === "zh" ? "配置" : "Configure"}
            </span>
          </summary>
          <div className={styles.advancedList}>
          {targetPeerIds.map(peerId => {
            const strategy = currentStrategy(peerId);
            const peerSessions = sessions.filter(session => session.peer_id === peerId);
            const sessionIds = new Set(peerSessions.map(session => session.session_id));
            if (strategy.kind === "existing" && !sessionIds.has(strategy.session_id)) {
              peerSessions.unshift({
                peer_id: peerId,
                session_id: strategy.session_id,
                title: undefined,
                workspace_path: undefined,
                run_state: undefined,
                updated_at: 0,
              });
            }
            return (
              <details className={styles.advanced} key={peerId}>
                <summary>
                  <span>{peerLabel(peerMap.get(peerId), peerId)}</span>
                  <span className={styles.strategySummary}>{strategyLabel(strategy, messages)}</span>
                </summary>
                <div className={styles.advancedBody}>
                  <label className={styles.fieldLabel} htmlFor={`${instanceId}-strategy-${safeIdPart(peerId)}`}>{messages.session}</label>
                  <select
                    id={`${instanceId}-strategy-${safeIdPart(peerId)}`}
                    className={styles.control}
                    value={strategy.kind}
                    disabled={disabled || actionBusy}
                    onChange={event => {
                      const mode = event.currentTarget.value;
                      if (mode === "auto") setStrategy(peerId, { kind: "auto" });
                      else if (mode === "existing") {
                        const sessionId = peerSessions[0]?.session_id;
                        if (sessionId) setStrategy(peerId, { kind: "existing", session_id: sessionId });
                      } else {
                        setStrategy(peerId, {
                          kind: "new",
                          cwd: room.default_cwd?.trim() || undefined,
                        });
                      }
                    }}
                  >
                    <option value="auto">{messages.strategyAuto}</option>
                    <option value="existing" disabled={!peerSessions.length}>{messages.strategyExisting}</option>
                    <option value="new">{messages.strategyNew}</option>
                  </select>

                  <label className={styles.fieldLabel} htmlFor={`${instanceId}-model-${safeIdPart(peerId)}`}>
                    {locale === "zh" ? "模型覆写（可选）" : "Model override (optional)"}
                  </label>
                  <input
                    id={`${instanceId}-model-${safeIdPart(peerId)}`}
                    className={styles.control}
                    value={modelOverrides[peerId] ?? ""}
                    placeholder={locale === "zh" ? "留空则使用默认模型" : "Leave blank for default model"}
                    disabled={disabled || actionBusy}
                    onChange={event => {
                      const nextModel = event.currentTarget.value;
                      setModelOverrides(current => ({ ...current, [peerId]: nextModel }));
                      setActionError(null);
                    }}
                  />

                  {strategy.kind === "existing" && (
                    <select
                      className={styles.control}
                      value={strategy.session_id}
                      aria-label={`${messages.session}: ${peerLabel(peerMap.get(peerId), peerId)}`}
                      disabled={disabled || actionBusy || !peerSessions.length}
                      onChange={event => setStrategy(peerId, { kind: "existing", session_id: event.currentTarget.value })}
                    >
                      {peerSessions.length ? peerSessions.map(session => (
                        <option key={session.session_id} value={session.session_id}>
                          {session.title?.trim() || session.session_id}
                        </option>
                      )) : <option value="">{messages.noSessions}</option>}
                    </select>
                  )}

                  {strategy.kind === "new" && (
                    <>
                      <label className={styles.fieldLabel} htmlFor={`${instanceId}-cwd-${safeIdPart(peerId)}`}>{messages.cwd}</label>
                      <input
                        id={`${instanceId}-cwd-${safeIdPart(peerId)}`}
                        className={styles.control}
                        value={strategy.cwd ?? ""}
                        list={workspaceListId}
                        disabled={disabled || actionBusy}
                        onChange={event => setStrategy(peerId, {
                          ...strategy,
                          cwd: event.currentTarget.value,
                        })}
                      />
                      <label className={styles.fieldLabel} htmlFor={`${instanceId}-title-${safeIdPart(peerId)}`}>{messages.title}</label>
                      <input
                        id={`${instanceId}-title-${safeIdPart(peerId)}`}
                        className={styles.control}
                        value={strategy.title ?? ""}
                        disabled={disabled || actionBusy}
                        onChange={event => setStrategy(peerId, {
                          ...strategy,
                          title: event.currentTarget.value,
                        })}
                      />
                      {onCreateWorktree && (
                        worktreeModuleActive ? (
                          <Button
                            type="button"
                            variant="ghost"
                            onClick={() => void createWorktree(peerId, strategy)}
                            busy={creatingWorktree === peerId}
                            disabled={disabled || actionBusy}
                          >
                            {messages.createWorktree}
                          </Button>
                        ) : (
                          <div className={styles.fieldHint}>
                            <span>{modMsg.gatingWorktreeHint} </span>
                            <Button
                              type="button"
                              variant="ghost"
                              onClick={() => openSettings("modules")}
                            >
                              {modMsg.openModulesSettings}
                            </Button>
                          </div>
                        )
                      )}
                    </>
                  )}
                </div>
              </details>
            );
          })}
          </div>
        </details>
      )}

      <datalist id={workspaceListId}>
        {workspaceCandidates.map(candidate => <option key={candidate} value={candidate} />)}
      </datalist>

      {displayError && <div className={styles.error} role="alert">{displayError}</div>}
      {!targetPeerIds.length && <div className={styles.emptyRecipients}>{messages.noRecipients}</div>}

      <div className={styles.footer}>
        <span className={styles.footerHint}>{room.title}</span>
        <Button
          type="button"
          variant="primary"
          busy={sendingNow}
          disabled={!canSend}
          onClick={() => void send()}
        >
          {sendingNow ? messages.sending : messages.send}
        </Button>
      </div>
    </section>
  );
}
