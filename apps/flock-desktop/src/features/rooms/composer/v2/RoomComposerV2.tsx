import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
  type SyntheticEvent,
} from "react";
import { ArrowUp, AtSign, Check, Loader2, Paperclip, Users, X } from "lucide-react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Textarea } from "@/components/ui/textarea";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/Tooltip";
import { cn } from "@/lib/utils";
import type { DeliveryRecord, PeerModelsResponse, SessionStrategy } from "../../../../types";
import { AttachmentTray } from "./AttachmentTray";
import { DeliveryStrip } from "./DeliveryStrip";
import { MentionPopover } from "./MentionPopover";
import { getComposerV2Messages, type ComposerV2Locale } from "./messages";
import {
  buildTargetRoutes,
  clearAtMentions,
  defaultUploadRoomAttachment,
  extractClipboardFiles,
  getAtAutocompleteTokenAtCursor,
  groupMentionSuggestions,
  isImageMimeOrName,
  MAX_ATTACHMENT_BYTES,
  parseAtMentions,
  peerInitials,
  rankMentionSuggestions,
  resolveAllowedModelsForPeers,
  resolveAutocompleteKeyAction,
  resolveTargets,
  shortHarnessBadge,
  shouldSendOnKeyDown,
  toOutgoingAttachments,
  type ComposerAttachmentItem,
  type ComposerKeyDownInput,
  type ComposerV2Peer,
  type ComposerV2ReplyMessage,
  type ComposerV2Room,
  type ComposerV2SendPayload,
  type ComposerV2Session,
  type ModelCatalogGroup,
  type UploadRoomAttachmentFn,
} from "./model";
import { ModelSelector } from "./ModelSelector";
import { SessionStrategyPopover } from "./SessionStrategyPopover";

export interface RoomComposerV2Props {
  peers: readonly ComposerV2Peer[];
  room: ComposerV2Room;
  sessions?: readonly ComposerV2Session[];
  deliveries?: readonly DeliveryRecord[];
  onSend: (payload: ComposerV2SendPayload) => void | Promise<void>;
  onUploadAttachment?: UploadRoomAttachmentFn;
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  modelsLoading?: boolean;
  modelCatalog?: readonly ModelCatalogGroup[];
  replyTo?: ComposerV2ReplyMessage | null;
  onCancelReply?: () => void;
  locale?: ComposerV2Locale;
  value?: string;
  defaultValue?: string;
  onDraftChange?: (value: string) => void;
  disabled?: boolean;
  busy?: boolean;
  error?: string | null;
  className?: string;
}

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message.trim() ? error.message : fallback;
}

function peerLabel(peer: ComposerV2Peer | undefined, peerId: string): string {
  return peer?.display_name?.trim() || peerId;
}

function compactMessage(content: string): string {
  const singleLine = content.replace(/\s+/g, " ").trim();
  return singleLine.length > 140 ? `${singleLine.slice(0, 137)}…` : singleLine;
}

function safeIdPart(value: string): string {
  return value.replace(/[^A-Za-z0-9_-]+/g, "-") || "item";
}

function makeLocalId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `${prefix}-${crypto.randomUUID()}`;
  }
  return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

export function RoomComposerV2({
  peers,
  room,
  sessions = [],
  deliveries = [],
  onSend,
  onUploadAttachment,
  peerModelsById,
  modelsLoading = false,
  modelCatalog,
  replyTo,
  onCancelReply,
  locale = "en",
  value,
  defaultValue = "",
  onDraftChange,
  disabled = false,
  busy = false,
  error,
  className,
}: RoomComposerV2Props) {
  const messages = getComposerV2Messages(locale);
  const instanceId = safeIdPart(useId());
  const controlled = value !== undefined;

  const [internalDraft, setInternalDraft] = useState(defaultValue);
  const [cursorOffset, setCursorOffset] = useState(controlled ? value.length : defaultValue.length);
  const [pinnedTargetIds, setPinnedTargetIds] = useState<string[]>([]);
  const [strategyOverrides, setStrategyOverrides] = useState<Record<string, SessionStrategy>>({});
  const [selectedModel, setSelectedModel] = useState("");
  const [attachments, setAttachments] = useState<ComposerAttachmentItem[]>([]);
  const [autocompleteOpen, setAutocompleteOpen] = useState(false);
  const [recipientPickerOpen, setRecipientPickerOpen] = useState(false);
  const [highlightedIndex, setHighlightedIndex] = useState(0);
  const [draggingOver, setDraggingOver] = useState(false);
  const [sending, setSending] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);
  const objectUrlsRef = useRef<Set<string>>(new Set());

  const draft = value ?? internalDraft;
  const roomDeliveries = useMemo(
    () => deliveries.filter((d) => !d.room_id || d.room_id === room.id),
    [deliveries, room.id],
  );
  const autocompleteId = `${instanceId}-mention-listbox`;
  const peerMap = useMemo(() => new Map(peers.map((peer) => [peer.id, peer])), [peers]);
  const roomMembers = room.members ?? peers.map((peer) => peer.id);

  const mentionedPeerIds = useMemo(() => parseAtMentions(draft, peers), [draft, peers]);
  const targetPeerIds = useMemo(
    () => resolveTargets(draft, roomMembers, peers, pinnedTargetIds),
    [draft, peers, pinnedTargetIds, roomMembers],
  );
  const targetPeers = useMemo(
    () => targetPeerIds.map((id) => peerMap.get(id)).filter((peer): peer is ComposerV2Peer => Boolean(peer)),
    [peerMap, targetPeerIds],
  );
  const defaultRoutes = useMemo(
    () => buildTargetRoutes(targetPeerIds, room),
    [room, targetPeerIds],
  );

  const token = useMemo(
    () => getAtAutocompleteTokenAtCursor(draft, cursorOffset),
    [cursorOffset, draft],
  );
  const suggestions = useMemo(
    () => (token ? rankMentionSuggestions(peers, roomMembers, token.query) : []),
    [peers, roomMembers, token],
  );
  const highlightedPeer = suggestions[highlightedIndex];
  const highlightedOptionId = highlightedPeer
    ? `${autocompleteId}-option-${safeIdPart(highlightedPeer.id)}-${highlightedIndex}`
    : undefined;

  const hasUploadingAttachments = attachments.some((item) => item.status === "uploading");
  const readyAttachments = useMemo(() => toOutgoingAttachments(attachments), [attachments]);
  const sendingNow = sending || busy;
  const hasContent = draft.trim().length > 0 || readyAttachments.length > 0;
  const canSend = hasContent && targetPeerIds.length > 0 && !disabled && !sendingNow && !hasUploadingAttachments;
  const displayError = actionError ?? error;
  const isTargeted = mentionedPeerIds.length > 0 || pinnedTargetIds.length > 0;
  const recipientGroups = useMemo(
    () => groupMentionSuggestions(peers, roomMembers, ""),
    [peers, roomMembers],
  );
  const resolvedModels = useMemo(
    () => resolveAllowedModelsForPeers(targetPeers, peerModelsById, modelCatalog ?? []),
    [modelCatalog, peerModelsById, targetPeers],
  );

  // Auto-reset selectedModel if target peers changed and it is no longer valid for them.
  useEffect(() => {
    if (selectedModel && !resolvedModels.allowedIds.has(selectedModel)) {
      setSelectedModel("");
    }
  }, [resolvedModels.allowedIds, selectedModel]);

  const revokeObjectUrl = useCallback((url: string | undefined) => {
    if (!url || !objectUrlsRef.current.has(url)) return;
    objectUrlsRef.current.delete(url);
    if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      URL.revokeObjectURL(url);
    }
  }, []);

  const clearAllObjectUrls = useCallback(() => {
    for (const url of objectUrlsRef.current) {
      if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
        URL.revokeObjectURL(url);
      }
    }
    objectUrlsRef.current.clear();
  }, []);

  useEffect(() => () => clearAllObjectUrls(), [clearAllObjectUrls]);

  // Reset per-room transient state cleanly when switching rooms.
  useEffect(() => {
    setPinnedTargetIds([]);
    setStrategyOverrides({});
    setSelectedModel("");
    setAttachments([]);
    clearAllObjectUrls();
    setAutocompleteOpen(false);
    setHighlightedIndex(0);
    setCursorOffset(0);
    setActionError(null);
    dragDepthRef.current = 0;
    setDraggingOver(false);
  }, [clearAllObjectUrls, room.id]);

  // Keep textarea height softly auto-fitted up to a comfortable cap.
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 48), 220)}px`;
  }, [draft]);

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

  function togglePinnedTarget(peerId: string) {
    setPinnedTargetIds((current) =>
      current.includes(peerId)
        ? current.filter((id) => id !== peerId)
        : [...current, peerId],
    );
  }

  function selectMention(peer: ComposerV2Peer) {
    if (!token) return;
    const suffix = draft.slice(token.end);
    const separator = suffix && /^\s/.test(suffix) ? "" : " ";
    const inserted = `@${peer.id}${separator}`;
    const next = draft.slice(0, token.start) + inserted + suffix;
    const nextCursor = token.start + inserted.length;
    setDraft(next);
    setCursorOffset(nextCursor);
    setAutocompleteOpen(false);
    setHighlightedIndex(0);
    setPinnedTargetIds((current) => (current.includes(peer.id) ? current : [...current, peer.id]));
    const focusAndSelect = () => {
      textareaRef.current?.focus();
      textareaRef.current?.setSelectionRange(nextCursor, nextCursor);
    };
    if (typeof requestAnimationFrame === "function") requestAnimationFrame(focusAndSelect);
    else focusAndSelect();
  }

  function clearTargets() {
    const next = clearAtMentions(draft, peers);
    setDraft(next);
    setPinnedTargetIds([]);
    setCursorOffset(next.length);
    textareaRef.current?.focus();
  }

  function removePinnedTarget(peerId: string) {
    setPinnedTargetIds((current) => current.filter((id) => id !== peerId));
  }

  const uploadFn = onUploadAttachment ?? defaultUploadRoomAttachment;

  const uploadSingleFile = useCallback(async (localId: string, file: File) => {
    if (file.size > MAX_ATTACHMENT_BYTES) {
      setAttachments((current) =>
        current.map((item) =>
          item.localId === localId
            ? { ...item, status: "error", error: messages.uploadTooLarge, progress: 0 }
            : item,
        ),
      );
      return;
    }

    setAttachments((current) =>
      current.map((item) =>
        item.localId === localId
          ? { ...item, status: "uploading", error: undefined, progress: 10 }
          : item,
      ),
    );

    try {
      const uploaded = await uploadFn(room.id, file, {
        onProgress: (percent) => {
          setAttachments((current) =>
            current.map((item) =>
              item.localId === localId
                ? { ...item, progress: Math.max(0, Math.min(100, percent)) }
                : item,
            ),
          );
        },
      });
      setAttachments((current) =>
        current.map((item) =>
          item.localId === localId
            ? {
                ...item,
                status: "ready",
                progress: 100,
                uploaded,
                name: uploaded.name || item.name,
                isImage: uploaded.is_image ?? item.isImage,
                previewUrl: uploaded.preview_url ?? item.previewUrl,
              }
            : item,
        ),
      );
    } catch (uploadError) {
      setAttachments((current) =>
        current.map((item) =>
          item.localId === localId
            ? {
                ...item,
                status: "error",
                progress: 0,
                error: errorMessage(uploadError, messages.uploadFailed),
              }
            : item,
        ),
      );
    }
  }, [messages.uploadFailed, messages.uploadTooLarge, room.id, uploadFn]);

  const enqueueFiles = useCallback((files: readonly File[]) => {
    if (files.length === 0 || disabled) return;
    setActionError(null);

    const newItems: ComposerAttachmentItem[] = files.map((file) => {
      const localId = makeLocalId("att");
      const isImage = isImageMimeOrName(file.type, file.name);
      const tooLarge = file.size > MAX_ATTACHMENT_BYTES;
      let previewUrl: string | undefined;
      if (isImage && !tooLarge && typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
        previewUrl = URL.createObjectURL(file);
        objectUrlsRef.current.add(previewUrl);
      }
      return {
        localId,
        file,
        name: file.name || "attachment",
        mimeType: file.type || "application/octet-stream",
        sizeBytes: file.size ?? 0,
        isImage,
        previewUrl,
        progress: tooLarge ? 0 : 10,
        status: tooLarge ? "error" : "uploading",
        ...(tooLarge ? { error: messages.uploadTooLarge } : {}),
      };
    });

    setAttachments((current) => [...current, ...newItems]);
    for (const item of newItems) {
      if (item.file && item.status === "uploading") void uploadSingleFile(item.localId, item.file);
    }
  }, [disabled, messages.uploadTooLarge, uploadSingleFile]);

  function onFileInputChange(event: ChangeEvent<HTMLInputElement>) {
    const fileList = event.currentTarget.files;
    if (fileList && fileList.length > 0) {
      enqueueFiles(Array.from(fileList));
    }
    event.currentTarget.value = "";
  }

  function onPaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    const pastedImages = extractClipboardFiles(event.clipboardData);
    if (pastedImages.length > 0) {
      event.preventDefault();
      enqueueFiles(pastedImages);
    }
  }

  function onDragEnter(event: DragEvent<HTMLDivElement>) {
    if (disabled) return;
    const types = Array.from(event.dataTransfer?.types ?? []);
    if (!types.includes("Files")) return;
    event.preventDefault();
    dragDepthRef.current += 1;
    setDraggingOver(true);
  }

  function onDragOver(event: DragEvent<HTMLDivElement>) {
    if (disabled || !draggingOver) return;
    event.preventDefault();
  }

  function onDragLeave(event: DragEvent<HTMLDivElement>) {
    if (!draggingOver) return;
    event.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setDraggingOver(false);
  }

  function onDrop(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    dragDepthRef.current = 0;
    setDraggingOver(false);
    if (disabled) return;
    const droppedFiles = Array.from(event.dataTransfer?.files ?? []);
    if (droppedFiles.length > 0) enqueueFiles(droppedFiles);
  }

  function removeAttachment(localId: string) {
    setAttachments((current) => {
      const target = current.find((item) => item.localId === localId);
      if (target?.previewUrl) revokeObjectUrl(target.previewUrl);
      return current.filter((item) => item.localId !== localId);
    });
  }

  function retryAttachment(localId: string) {
    const target = attachments.find((item) => item.localId === localId);
    if (target?.file) void uploadSingleFile(localId, target.file);
  }

  async function send() {
    if (hasUploadingAttachments) {
      setActionError(messages.waitForUploads);
      return;
    }
    if (!canSend) return;

    const effectiveModel = selectedModel && resolvedModels.allowedIds.has(selectedModel)
      ? selectedModel
      : "";

    setSending(true);
    setActionError(null);
    try {
      await onSend({
        content: draft,
        targets: buildTargetRoutes(targetPeerIds, room, strategyOverrides, {}, effectiveModel),
        ...(replyTo?.id ? { reply_to: replyTo.id } : {}),
        ...(readyAttachments.length > 0 ? { attachments: readyAttachments } : {}),
      });
      setDraft("");
      setCursorOffset(0);
      setPinnedTargetIds([]);
      setStrategyOverrides({});
      setAttachments([]);
      clearAllObjectUrls();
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

    const action = resolveAutocompleteKeyAction(
      keyInput,
      Boolean(autocompleteOpen && token),
      suggestions.length > 0,
    );

    if (action === "ignore-composition") return;
    if (action === "move-next") {
      event.preventDefault();
      setHighlightedIndex((idx) => (idx + 1) % suggestions.length);
      return;
    }
    if (action === "move-previous") {
      event.preventDefault();
      setHighlightedIndex((idx) => (idx - 1 + suggestions.length) % suggestions.length);
      return;
    }
    if (action === "select" && token) {
      event.preventDefault();
      selectMention(suggestions[highlightedIndex] ?? suggestions[0]);
      return;
    }
    if (action === "close") {
      event.preventDefault();
      setAutocompleteOpen(false);
      return;
    }

    if (shouldSendOnKeyDown(keyInput)) {
      event.preventDefault();
      void send();
    }
  }

  return (
    <TooltipProvider delayDuration={250}>
      <section
        className={cn("mx-auto w-full max-w-[800px]", className)}
        aria-busy={sendingNow || hasUploadingAttachments || undefined}
      >
        <div
          onDragEnter={onDragEnter}
          onDragOver={onDragOver}
          onDragLeave={onDragLeave}
          onDrop={onDrop}
          className={cn(
            "relative rounded-2xl bg-card text-card-foreground",
            "shadow-[0_10px_32px_-14px_rgba(15,23,42,0.22)] ring-1 ring-border/70",
            "transition-shadow duration-200 focus-within:ring-[#4f5ee8]/50",
            draggingOver && "ring-2 ring-[#4f5ee8]/70",
          )}
        >
          {/* Floating @ mention popover */}
          {autocompleteOpen && token && (
            <MentionPopover
              id={autocompleteId}
              peers={peers}
              roomMembers={roomMembers}
              query={token.query}
              highlightedIndex={highlightedIndex}
              messages={messages}
              onHighlight={setHighlightedIndex}
              onSelect={selectMention}
              safeIdPart={safeIdPart}
            />
          )}

          {/* Hairline top shimmer delivery progress & expandable queue */}
          <DeliveryStrip
            roomId={room.id}
            deliveries={roomDeliveries}
            peers={peers}
            sending={sendingNow}
            messages={messages}
          />

          {/* Compact reply strip */}
          {replyTo && (
            <div className="flex items-center justify-between gap-2 rounded-t-2xl bg-secondary/40 px-3.5 py-1.5 text-xs">
              <div className="flex min-w-0 items-center gap-1.5">
                <span className="shrink-0 font-medium text-primary">
                  {messages.reply} {peerLabel(peerMap.get(replyTo.from_peer), replyTo.from_peer)}
                </span>
                <span className="truncate text-muted-foreground">{compactMessage(replyTo.content)}</span>
              </div>
              {onCancelReply && (
                <button
                  type="button"
                  onClick={onCancelReply}
                  disabled={disabled || sendingNow}
                  aria-label={messages.cancelReply}
                  className="shrink-0 rounded-md p-0.5 text-muted-foreground hover:bg-background/60 hover:text-foreground"
                >
                  <X className="h-3.5 w-3.5" aria-hidden="true" />
                </button>
              )}
            </div>
          )}

          {/* Attachment previews & file pills inside top of island */}
          <AttachmentTray
            items={attachments}
            messages={messages}
            disabled={disabled || sendingNow}
            onRemove={removeAttachment}
            onRetry={retryAttachment}
          />

          {/* Editor textarea */}
          <div className="px-3.5 pt-2.5 pb-1.5">
            <Textarea
              ref={textareaRef}
              value={draft}
              onChange={onTextChange}
              onSelect={onTextPositionChange}
              onClick={onTextPositionChange}
              onKeyDown={onTextKeyDown}
              onPaste={onPaste}
              placeholder={messages.placeholder}
              aria-label={messages.placeholder}
              aria-expanded={autocompleteOpen}
              aria-controls={autocompleteOpen ? autocompleteId : undefined}
              aria-activedescendant={autocompleteOpen ? highlightedOptionId : undefined}
              disabled={disabled || sendingNow}
              rows={2}
              className={cn(
                "min-h-[48px] max-h-[220px] w-full resize-none border-0 bg-transparent p-0 text-sm leading-relaxed",
                "shadow-none outline-none ring-0 focus-visible:border-0 focus-visible:ring-0",
                "placeholder:text-muted-foreground/75",
              )}
            />
          </div>

          {/* Inline error hint */}
          {displayError && (
            <div
              role="alert"
              className="mx-3.5 mb-1.5 rounded-lg bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive"
            >
              {displayError}
            </div>
          )}

          {/* Bottom inline controls + embedded primary send button */}
          <div className="flex flex-wrap items-center justify-between gap-2 px-2.5 pb-2.5 pt-1">
            {/* Left controls: upload, @ recipients, session strategy (no workspace controls) */}
            <div className="flex min-w-0 flex-wrap items-center gap-1">
              <input
                ref={fileInputRef}
                type="file"
                multiple
                className="hidden"
                aria-hidden="true"
                onChange={onFileInputChange}
              />

              <Tooltip>
                <TooltipTrigger asChild>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon"
                    disabled={disabled || sendingNow}
                    aria-label={messages.attachFile}
                    onClick={() => fileInputRef.current?.click()}
                    className="h-7 w-7 rounded-lg text-muted-foreground hover:bg-secondary hover:text-foreground"
                  >
                    <Paperclip className="h-3.5 w-3.5" aria-hidden="true" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent side="top">{messages.attachFile}</TooltipContent>
              </Tooltip>

              <Popover open={recipientPickerOpen} onOpenChange={setRecipientPickerOpen}>
                <PopoverTrigger asChild>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={disabled || sendingNow}
                    aria-label={messages.mentionLabel}
                    className={cn(
                      "h-7 gap-1 rounded-lg px-2 text-xs font-normal",
                      isTargeted
                        ? "bg-primary/10 text-primary hover:bg-primary/15"
                        : "text-muted-foreground hover:bg-secondary hover:text-foreground",
                    )}
                  >
                    <AtSign className="h-3.5 w-3.5" aria-hidden="true" />
                    {!isTargeted && (
                      <span>{targetPeerIds.length > 0 ? messages.allMembers : messages.noRecipients}</span>
                    )}
                  </Button>
                </PopoverTrigger>
                <PopoverContent align="start" side="top" className="w-72 overflow-hidden rounded-xl p-1.5 shadow-lg">
                  <div className="px-2.5 pb-1 pt-0.5 text-[10px] font-medium uppercase tracking-wider text-muted-foreground">
                    {messages.recipientsPickerTitle}
                  </div>
                  <button
                    type="button"
                    disabled={disabled || sendingNow}
                    onClick={() => {
                      clearTargets();
                      setRecipientPickerOpen(false);
                    }}
                    className={cn(
                      "flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left transition-colors",
                      !isTargeted
                        ? "bg-primary/12 text-foreground"
                        : "text-foreground/90 hover:bg-secondary/70",
                    )}
                  >
                    <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-primary/15 text-primary">
                      <Users className="h-3.5 w-3.5" aria-hidden="true" />
                    </span>
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-xs font-medium">{messages.recipientsAllOption}</span>
                      <span className="truncate text-[10px] text-muted-foreground">{messages.recipientsAllHint}</span>
                    </span>
                    {!isTargeted && <Check className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />}
                  </button>

                  {recipientGroups.length > 0 && (
                    <ScrollArea className="mt-1 max-h-56 border-t border-border/50 pt-1">
                      {recipientGroups.map((section, idx) => (
                        <div key={section.group} className={idx > 0 ? "mt-1.5 border-t border-border/40 pt-1.5" : undefined}>
                          <div className="px-2.5 pb-1 text-[10px] font-medium uppercase tracking-wider text-muted-foreground">
                            {section.group === "room"
                              ? messages.mentionRoomMembers
                              : section.group === "online"
                                ? messages.mentionOnlinePeers
                                : messages.mentionOtherPeers}
                          </div>
                          <div className="flex flex-col gap-0.5">
                            {section.peers.map((peer) => {
                              const selected = pinnedTargetIds.includes(peer.id) || mentionedPeerIds.includes(peer.id);
                              return (
                                <button
                                  key={peer.id}
                                  type="button"
                                  role="checkbox"
                                  aria-checked={selected}
                                  disabled={disabled || sendingNow}
                                  onClick={() => togglePinnedTarget(peer.id)}
                                  className={cn(
                                    "flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left transition-colors",
                                    selected
                                      ? "bg-primary/12 text-foreground"
                                      : "text-foreground/90 hover:bg-secondary/70",
                                  )}
                                >
                                  <span className="relative shrink-0">
                                    <Avatar className="h-6 w-6">
                                      <AvatarFallback className="bg-primary/15 text-[10px] font-semibold text-primary">
                                        {peerInitials(peer)}
                                      </AvatarFallback>
                                    </Avatar>
                                    <span
                                      className={cn(
                                        "absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full ring-2 ring-popover",
                                        peer.busy ? "bg-amber-400" : peer.online ? "bg-emerald-500" : "bg-muted-foreground/40",
                                      )}
                                    />
                                  </span>
                                  <span className="flex min-w-0 flex-1 flex-col">
                                    <span className="truncate text-xs font-medium leading-tight">
                                      {peer.display_name || peer.id}
                                    </span>
                                    <span className="truncate text-[10px] text-muted-foreground">@{peer.id}</span>
                                  </span>
                                  <Badge variant="secondary" className="shrink-0 rounded px-1.5 py-0 text-[10px] text-muted-foreground">
                                    {shortHarnessBadge(peer.harness_kind ?? peer.id)}
                                  </Badge>
                                  {selected && <Check className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />}
                                </button>
                              );
                            })}
                          </div>
                        </div>
                      ))}
                    </ScrollArea>
                  )}
                </PopoverContent>
              </Popover>

              {isTargeted && targetPeerIds.length > 0 && (
                <div className="flex flex-wrap items-center gap-1" aria-label={messages.recipients}>
                  {targetPeerIds.map((peerId) => {
                    const isPinnedOnly = pinnedTargetIds.includes(peerId) && !mentionedPeerIds.includes(peerId);
                    return (
                      <Badge
                        key={peerId}
                        variant="secondary"
                        className="h-6 gap-1 rounded-md bg-primary/10 px-1.5 text-[11px] font-medium text-primary hover:bg-primary/15"
                      >
                        <span>@{peerLabel(peerMap.get(peerId), peerId)}</span>
                        {isPinnedOnly && (
                          <button
                            type="button"
                            onClick={() => removePinnedTarget(peerId)}
                            aria-label={`${messages.clearTargets}: ${peerId}`}
                            className="rounded-sm hover:text-foreground"
                          >
                            <X className="h-2.5 w-2.5" aria-hidden="true" />
                          </button>
                        )}
                      </Badge>
                    );
                  })}
                  <button
                    type="button"
                    onClick={clearTargets}
                    disabled={disabled || sendingNow}
                    className="px-1 text-[11px] text-muted-foreground transition-colors hover:text-foreground"
                  >
                    {messages.clearTargets}
                  </button>
                </div>
              )}

              <SessionStrategyPopover
                targetPeerIds={targetPeerIds}
                peers={peers}
                sessions={sessions}
                overrides={strategyOverrides}
                defaultRoutes={defaultRoutes}
                messages={messages}
                disabled={disabled || sendingNow}
                onChangeStrategy={(peerId, strategy) => {
                  setStrategyOverrides((current) => ({ ...current, [peerId]: strategy }));
                }}
              />
            </div>

            {/* Right controls: model selector + embedded blue-purple send button */}
            <div className="ml-auto flex items-center gap-1.5">
              <ModelSelector
                value={selectedModel}
                onChange={(nextModel) => {
                  setSelectedModel(nextModel);
                  setActionError(null);
                }}
                targetPeers={targetPeers}
                peerModelsById={peerModelsById}
                loading={modelsLoading}
                catalog={modelCatalog}
                messages={messages}
                disabled={disabled || sendingNow}
              />

              <Button
                type="button"
                size="sm"
                disabled={!canSend}
                aria-label={sendingNow ? messages.sending : messages.send}
                onClick={() => void send()}
                className={cn(
                  "h-8 w-8 rounded-xl p-0 text-white shadow-sm transition-all",
                  "bg-gradient-to-br from-[#4f5ee8] to-[#7c5cf2] hover:brightness-110",
                  "disabled:opacity-35 disabled:shadow-none",
                )}
              >
                {sendingNow ? (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                ) : (
                  <ArrowUp className="h-4 w-4" aria-hidden="true" />
                )}
              </Button>
            </div>
          </div>

          {/* Drag-and-drop soft overlay */}
          {draggingOver && (
            <div className="pointer-events-none absolute inset-0 flex items-center justify-center rounded-2xl bg-card/90 backdrop-blur-[2px]">
              <div className="flex items-center gap-2 rounded-xl bg-primary/10 px-4 py-2 text-xs font-medium text-primary ring-1 ring-primary/30">
                <Paperclip className="h-3.5 w-3.5" aria-hidden="true" />
                <span>{messages.dropToUpload}</span>
              </div>
            </div>
          )}

          {/* Subtle 2px bottom blue-purple micro-glow accent line */}
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-x-4 bottom-0 h-[2px] rounded-full bg-gradient-to-r from-[#4f5ee8] via-[#7c5cf2] to-[#a855f7] opacity-80"
          />
        </div>
      </section>
    </TooltipProvider>
  );
}
