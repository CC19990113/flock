import {
  memo,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type MouseEvent,
} from "react";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  CornerUpLeft,
  Database,
  ExternalLink,
  HelpCircle,
  Reply,
  RotateCcw,
  Terminal,
  X,
} from "lucide-react";
import { Button, Chip } from "@heroui/react";
import { formatTimestamp, isTauriEnv } from "@/api";
import {
  Message,
  MessageContent,
  MessageFooter,
  MessageHeader,
  MessageResponse,
} from "@/components/ai-elements";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import { getHarnessShortLabel } from "@/harnesses";
import { fmt } from "@/i18n";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import { useDesktop } from "@/runtime";
import type {
  ChatMessage,
  DeliveryRecord,
  DeliveryStatus,
  PeerStatusSummary,
  SessionRef,
} from "@/types";
import type { WorkRecordHeightChange } from "../../record/view/WorkRecord";
import type { RoomItem } from "../../stream/view";
import type { DeliveryActions } from "../view/DeliveryGroup";
import { copyToClipboard, localSession, openSession } from "../view/session";
import { AttachmentsBar } from "./AttachmentsBar";
import { getTimelineV2Labels } from "./labels";
import { resolveAvatarUrl, resolveStrictSender } from "./sender";
import { messageReceipts, requestStage, roomDirection, stopAction, stopStatus, type RoomControl } from "./roomCoord";
import {
  formatCompactTokens,
  formatUsageTooltip,
  getTotalTokens,
  type MessageTokenUsage,
  resolveMessageUsage,
} from "./tokenUsage";
import { WorkRecordPill } from "./WorkRecordPill";

const LONG_MESSAGE_CHARS = 1400;
const LONG_MESSAGE_LINES = 28;

const DELIVERY_CHIP_COLOR: Record<
  DeliveryStatus,
  "default" | "accent" | "success" | "warning" | "danger"
> = {
  queued: "default",
  waiting_idle: "warning",
  debouncing: "default",
  dispatched: "accent",
  remote_waiting: "warning",
  delivered: "success",
  failed: "danger",
  cancelled: "default",
};

export interface MessageExpandSignal {
  expanded: boolean;
  seq: number;
}

export interface MessageV2Props {
  item: RoomItem;
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  peerAvatars?: Record<string, string>;
  replyTarget?: ChatMessage;
  sourceTarget?: ChatMessage;
  highlighted?: boolean;
  /** Whether a non-human card starts expanded (defaults to false). */
  defaultExpanded?: boolean;
  /** Thread-level expand/collapse-all signal; increments seq on every trigger. */
  expandSignal?: MessageExpandSignal | null;
  deliveries?: readonly DeliveryRecord[];
  actions: DeliveryActions & { readOnly?: boolean };
  onStopRequest?: (action: RoomControl) => void;
  onSupplement?: (message: ChatMessage) => void;
  onReply?: (message: ChatMessage) => void;
  onJumpToMessage?: (messageId: string) => void;
  onHeightChange?: (change: WorkRecordHeightChange) => void;
}

const DELIVERING_STATUSES = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

function deriveCardStatus(
  isStreaming: boolean,
  stage: ReturnType<typeof requestStage>,
  deliveries: readonly DeliveryRecord[] | undefined,
  labels: ReturnType<typeof getTimelineV2Labels>,
): {
  key: "running" | "failed" | "delivering" | "completed" | "cancelled" | Exclude<typeof stage, "unknown">;
  label: string;
  color: "accent" | "danger" | "warning" | "success";
  pulse: boolean;
} {
  if (isStreaming) {
    return {
      key: "running",
      label: labels.statusRunning,
      color: "accent",
      pulse: true,
    };
  }
  if (stage !== "unknown") {
    return { key: stage, label: labels.direction.stage[stage], pulse: false,
      color: stage === "delivered" ? "success" : stage === "failed" ? "danger" : "warning" };
  }
  if (deliveries?.some((d) => d.status === "failed")) {
    return {
      key: "failed",
      label: labels.statusFailed,
      color: "danger",
      pulse: false,
    };
  }
  if (deliveries?.some((d) => DELIVERING_STATUSES.has(d.status))) {
    return {
      key: "delivering",
      label: labels.statusDelivering,
      color: "warning",
      pulse: false,
    };
  }
  if (deliveries?.some((d) => d.status === "cancelled")) {
    return { key: "cancelled", label: labels.control.status.cancelled, color: "warning", pulse: false };
  }
  return {
    key: "completed",
    label: labels.statusCompleted,
    color: "success",
    pulse: false,
  };
}

function quoteSnippet(content: string) {
  const line = content.replace(/\s+/g, " ").trim();
  return line.length > 160 ? `${line.slice(0, 159)}…` : line;
}

function shouldFold(content: string): { foldable: boolean; lines: number } {
  const lines = content.split("\n").length;
  return {
    foldable: content.length > LONG_MESSAGE_CHARS || lines > LONG_MESSAGE_LINES,
    lines,
  };
}

function truncateFolded(content: string): string {
  const lines = content.split("\n");
  if (lines.length > 16) return `${lines.slice(0, 14).join("\n")}\n…`;
  if (content.length > 820) return `${content.slice(0, 800).trimEnd()}…`;
  return content;
}

export const MessageV2 = memo(function MessageV2({
  item,
  peers,
  sessions,
  peerAvatars,
  replyTarget,
  sourceTarget,
  highlighted = false,
  defaultExpanded = false,
  expandSignal = null,
  deliveries: queueDeliveries,
  actions,
  onStopRequest,
  onSupplement,
  onReply,
  onJumpToMessage,
  onHeightChange,
}: MessageV2Props) {
  const { t, resolvedLocale } = usePreferences();
  const labels = getTimelineV2Labels(resolvedLocale);
  const [notice, setNotice] = useState("");
  const [copiedMsg, setCopiedMsg] = useState(false);
  const [opening, setOpening] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [cardOpen, setCardOpen] = useState(
    Boolean(defaultExpanded || highlighted || expandSignal?.expanded),
  );
  const lastExpandSeqRef = useRef<number | null>(expandSignal?.seq ?? null);

  useEffect(() => {
    if (highlighted) {
      setCardOpen(true);
    }
  }, [highlighted]);

  useEffect(() => {
    if (!expandSignal) return;
    if (lastExpandSeqRef.current === expandSignal.seq) return;
    lastExpandSeqRef.current = expandSignal.seq;
    setCardOpen(expandSignal.expanded);
  }, [expandSignal]);

  const message = item.kind === "message" ? item.message : undefined;
  const deliveries = message ? messageReceipts(message, queueDeliveries) : queueDeliveries;
  const stage = message ? requestStage(message) : "unknown";
  const deliveryActions = stage === "stopped" ? { ...actions, readOnly: true } : actions;
  const stop = message && stage !== "stopped" && onStopRequest ? stopAction(message) : undefined;
  const stream = item.kind === "stream" ? item.stream : undefined;
  const rawFromPeer = message ? message.from_peer : stream?.peer_id;
  const roomId = message ? message.room_id : stream!.room_id;
  const session = stream?.session_id ?? message?.from_session;
  const sessionId = typeof session === "string" ? session : undefined;
  const rawTime = stream?.updated_at ?? message?.created_at;
  const timestamp =
    typeof rawTime === "number" && Number.isFinite(rawTime) ? rawTime : 0;

  const sender = resolveStrictSender(
    rawFromPeer,
    peers,
    labels,
    t.rooms.humanSender,
  );
  const avatarUrl = resolveAvatarUrl(
    sender.rawId,
    peerAvatars,
    sender.harnessKind,
  );
  const attachments = Array.isArray(message?.attachments)
    ? message.attachments.filter((att) => att && typeof att.name === "string")
    : [];
  const replyToId = message?.reply_to?.trim();
  const sourceId = message?.source_message_id?.trim();
  const textContent = stream?.text ?? message?.content ?? "";
  const { foldable, lines } = stream
    ? { foldable: false, lines: 0 }
    : shouldFold(textContent);
  const displayedText =
    foldable && !expanded ? truncateFolded(textContent) : textContent;

  const isAiReply =
    !sender.isHuman && !sender.isSystem && !sender.isUnknown;
  const messageWithUsage = message as
    | (ChatMessage & { token_usage?: MessageTokenUsage | null })
    | undefined;
  const hasExplicitUsage = Boolean(messageWithUsage?.token_usage);
  const usage =
    isAiReply || hasExplicitUsage
      ? resolveMessageUsage(messageWithUsage, stream?.text)
      : null;
  const usageTotal = usage ? getTotalTokens(usage) : 0;

  const canShowWorkRecord =
    isAiReply && Boolean(sessionId || stream || item.steps?.length);
  const canOpenLocal =
    sender.kind === "peer" &&
    sender.peer?.endpoint.kind === "local" &&
    sender.harnessKind !== "cloud" &&
    (isTauriEnv() ? !!localSession(sender.rawId, sessionId, peers, sessions) : !!sessionId?.trim());

  async function handleCopyMessage() {
    const ok = await copyToClipboard(textContent);
    if (!ok) {
      setNotice(labels.copyFailed);
      return;
    }
    setCopiedMsg(true);
    window.setTimeout(() => setCopiedMsg(false), 1400);
  }

  async function handleCopySession() {
    if (!sessionId) return;
    const ok = await copyToClipboard(sessionId);
    setNotice(ok ? labels.copiedSession : labels.copyFailed);
    window.setTimeout(() => setNotice(""), 1800);
  }

  async function handleOpen() {
    setOpening(true);
    try {
      setNotice(
        await openSession(
          sender.rawId,
          sessionId,
          peers,
          sessions,
          t.rooms,
          labels.copyFailed,
        ),
      );
    } finally {
      setOpening(false);
    }
  }

  function referenceButton(kind: "reply" | "source", id: string, target?: ChatMessage) {
    const label = kind === "reply" ? labels.direction.quote : labels.direction.source;
    const author = target?.id === id ? resolveStrictSender(target.from_peer, peers, labels, t.rooms.humanSender) : null;
    return <button
      type="button"
      data-reference={kind}
      aria-label={`${label} · ${id}`}
      onClick={() => onJumpToMessage?.(id)}
      disabled={!onJumpToMessage}
      title={onJumpToMessage ? `${labels.searchLocate} · ${label}` : id}
      className={cn(
        "mb-1.5 inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-lg bg-muted/60 px-2.5 py-1 text-left text-xs text-muted-foreground transition-colors",
        onJumpToMessage && "cursor-pointer hover:bg-primary/10 hover:text-foreground",
      )}
    >
      <CornerUpLeft className="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
      {replyToId && sourceId && replyToId !== sourceId && <span className="shrink-0">{label}</span>}
      {target && author ? (
        <span className="min-w-0 truncate">
          <strong className="font-semibold text-foreground/85">
            {author.label}
          </strong>{" "}
          {quoteSnippet(target.content)}
        </span>
      ) : (
        <span className="truncate font-mono text-[11px]">
          {id.slice(0, 12)}
          {id.length > 12 ? "…" : ""}
        </span>
      )}
    </button>;
  }

  const replyQuote = (
    <>
      {replyToId && referenceButton("reply", replyToId, replyTarget)}
      {sourceId && sourceId !== replyToId && referenceButton("source", sourceId, sourceTarget)}
    </>
  );

  const actionButtons = (
    <>
      <span title={labels.copyMessage} className="inline-flex">
        <Button
          type="button"
          variant="ghost"
          size="sm"
          isIconOnly
          aria-label={labels.copyMessage}
          onPress={() => void handleCopyMessage()}
          className="h-6 w-6 min-w-6 rounded-md p-0 text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
        >
          {copiedMsg ? (
            <Check className="h-3.5 w-3.5 text-emerald-500" aria-hidden="true" />
          ) : (
            <Copy className="h-3.5 w-3.5" aria-hidden="true" />
          )}
        </Button>
      </span>
      {canOpenLocal && (
        <span title={labels.openInApp} className="inline-flex">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            isDisabled={opening}
            aria-label={labels.openInApp}
            onPress={() => void handleOpen()}
            className="h-6 gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
          >
            <ExternalLink className="h-3 w-3" aria-hidden="true" />
            <span className="hidden sm:inline">{labels.openInApp}</span>
          </Button>
        </span>
      )}
      {stop && onStopRequest && (
        <Button type="button" variant="ghost" size="sm" className="h-6 px-1.5 text-[11px] text-destructive"
          onPress={() => onStopRequest(stop)}>{labels.control.title.stop}</Button>
      )}
      {message?.request_id?.trim() && stage !== "stopped" && sender.isHuman && onSupplement && (
        <Button type="button" variant="ghost" size="sm" className="h-6 px-1.5 text-[11px] text-primary"
          onPress={() => onSupplement(message)}>{labels.supplement}</Button>
      )}
      {message && onReply && (
        <span title={labels.reply} className="inline-flex">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-label={`${labels.reply} ${sender.label}`}
            onPress={() => onReply(message)}
            className="h-6 gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
          >
            <Reply className="h-3 w-3" aria-hidden="true" />
            <span className="hidden sm:inline">{labels.reply}</span>
          </Button>
        </span>
      )}
    </>
  );

  const usageBadge =
    usage && usageTotal > 0 ? (
      <span
        data-token-usage=""
        data-estimated={usage.estimated ? "true" : "false"}
        title={formatUsageTooltip(usage, resolvedLocale.startsWith("zh"))}
        className="inline-flex items-center gap-1 rounded-md bg-muted/50 px-1.5 py-0.5 tabular-nums text-muted-foreground/85 transition-colors hover:bg-muted hover:text-foreground"
      >
        <Database className="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
        <span>
          {usage.estimated
            ? `${labels.usageEstimatedPrefix}${formatCompactTokens(usageTotal)} ${labels.usageUnit}`
            : `${labels.usageLabel} ${formatCompactTokens(usageTotal)} ${labels.usageUnit}`}
        </span>
      </span>
    ) : null;

  // Right-aligned soft indigo-violet rounded bubble for human messages (no heavy border)
  if (sender.isHuman) {
    return (
      <Message
        role="user"
        data-row-key={item.key}
        data-message-id={message?.id}
        data-sender-kind="human"
        data-highlighted={highlighted || undefined}
        tabIndex={-1}
        className={cn(
          "group/msg gap-1 rounded-2xl px-1 py-1 transition-all outline-none",
          highlighted && "bg-primary/5 ring-2 ring-primary/45",
        )}
      >
        <div className="flex max-w-[82%] min-w-0 flex-col items-end">
          {replyQuote}
          <MessageContent className="rounded-[20px] rounded-tr-md bg-gradient-to-br from-[#4f5ee8]/12 to-[#a855f7]/10 px-4 py-2.5 text-[14.5px] leading-[1.6] text-foreground shadow-[0_1px_2px_rgba(15,23,42,0.04)] dark:from-[#4f5ee8]/22 dark:to-[#a855f7]/18">
            <MessageResponse className="text-[14.5px] leading-[1.6]">
              {displayedText}
            </MessageResponse>
            {foldable && (
              <button
                type="button"
                onClick={() => setExpanded((prev) => !prev)}
                className="mt-1.5 inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline"
              >
                {expanded ? (
                  <>
                    <ChevronUp className="h-3.5 w-3.5" aria-hidden="true" />
                    {labels.collapseMessage}
                  </>
                ) : (
                  <>
                    <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                    {labels.expandMessage.replace("{lines}", String(lines))}
                  </>
                )}
              </button>
            )}
            <AttachmentsBar attachments={attachments} labels={labels} />
          </MessageContent>
          <div className="mt-1 flex items-center gap-2 px-1">
            <div
              data-message-actions="human"
              className="flex items-center gap-0.5 text-muted-foreground/75 opacity-0 transition-opacity group-hover/msg:opacity-100 group-focus-within/msg:opacity-100 focus-within:opacity-100"
            >
              {actionButtons}
            </div>
            <span className="text-[11px] tabular-nums text-muted-foreground/75">
              {formatTimestamp(timestamp, resolvedLocale)}
            </span>
          </div>
        </div>
        {message && <Direction message={message} deliveries={deliveries} />}
        {notice && (
          <div role="status" className="px-2 text-[11px] text-muted-foreground">
            {notice}
          </div>
        )}
        {!!deliveries?.length && (
          <div className="flex max-w-[82%] flex-wrap justify-end gap-1.5 pt-0.5">
            {deliveries.map((record) => (
              <DeliveryPill
                key={record.id}
                record={record}
                actions={deliveryActions}
              />
            ))}
          </div>
        )}
      </Message>
    );
  }

  // Card-separated, default-collapsed AI replies (and subtle muted cards for system/unknown notices)
  const cardStatus = deriveCardStatus(Boolean(stream), stage, deliveries, labels);
  const formattedTime = formatTimestamp(timestamp, resolvedLocale);

  function handleToggleCard(event: MouseEvent<HTMLButtonElement>) {
    const wasOpen = cardOpen;
    const articleEl = event.currentTarget.closest("article");
    setCardOpen((prev) => !prev);
    if (wasOpen && articleEl && typeof window !== "undefined") {
      window.requestAnimationFrame(() => {
        const scroller = articleEl.closest("[data-room-timeline]");
        if (!scroller) return;
        if (
          articleEl.getBoundingClientRect().top <
          scroller.getBoundingClientRect().top
        ) {
          articleEl.scrollIntoView?.({ block: "nearest" });
        }
      });
    }
  }

  return (
    <Message
      role={isAiReply ? "assistant" : "system"}
      isStreaming={Boolean(stream)}
      data-row-key={item.key}
      data-message-id={message?.id}
      data-sender-kind={sender.kind}
      data-ai-card={isAiReply ? "true" : undefined}
      data-highlighted={highlighted || undefined}
      tabIndex={-1}
      className={cn(
        "group/msg relative min-w-0 max-w-full gap-0 rounded-[20px] px-0 transition-all duration-150 outline-none",
        isAiReply
          ? "bg-card shadow-[var(--surface-shadow)]"
          : "bg-secondary/50 shadow-[var(--surface-shadow)]",
        stream && "ring-1 ring-primary/35",
        highlighted && "ring-2 ring-primary/45",
      )}
    >
      {/* Airy clickable header bar (collapsed by default; sticky top while open) */}
      <MessageHeader
        data-ai-card-header=""
        className={cn(
          "w-full gap-0 p-0",
          cardOpen && [
            "sticky top-0 z-10 rounded-t-[20px] border-b border-border/50",
            isAiReply ? "bg-card" : "bg-secondary",
          ],
        )}
      >
        <button
          type="button"
          data-ai-card-toggle=""
          aria-expanded={cardOpen}
          title={cardOpen ? labels.collapseCard : labels.expandCard}
          onClick={handleToggleCard}
          className="flex w-full min-w-0 cursor-pointer items-center justify-between gap-3 rounded-[20px] px-5 py-3.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-primary/40"
        >
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {sender.isUnknown ? (
              <span
                aria-hidden="true"
                className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground"
              >
                <HelpCircle className="h-3.5 w-3.5" />
              </span>
            ) : sender.isSystem ? (
              <span
                aria-hidden="true"
                className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground"
              >
                <Terminal className="h-3.5 w-3.5" />
              </span>
            ) : (
              <PeerAvatar
                peerId={sender.rawId}
                harnessKind={sender.harnessKind}
                avatarUrl={avatarUrl}
                size={24}
              />
            )}

            <span
              className={cn(
                "truncate text-[13px] font-semibold",
                sender.isUnknown || sender.isSystem
                  ? "text-muted-foreground"
                  : "text-foreground",
              )}
            >
              {sender.label}
            </span>

            {sender.isUnknown && (
              <Chip size="sm" variant="secondary" color="default" className="h-5 px-1.5">
                <Chip.Label className="text-[10px]">{labels.unknownSender}</Chip.Label>
              </Chip>
            )}
            {sender.isSystem && (
              <Chip size="sm" variant="soft" color="default" className="h-5 px-1.5">
                <Chip.Label className="text-[10px]">{labels.systemSender}</Chip.Label>
              </Chip>
            )}
            {sender.harnessKind &&
              sender.harnessKind !== "remote" &&
              !sender.isSystem &&
              !sender.isUnknown && (
                <Chip size="sm" variant="soft" color="default" className="h-5 px-1.5">
                  <Chip.Label className="text-[10px] font-medium">
                    {getHarnessShortLabel(t, sender.harnessKind)}
                  </Chip.Label>
                </Chip>
              )}
            {sender.isRemote && (
              <Chip size="sm" variant="soft" color="success" className="h-5 px-1.5">
                <Chip.Label className="text-[10px]">
                  {t.roster.remoteBadge}
                </Chip.Label>
              </Chip>
            )}

            <Chip
              size="sm"
              variant="soft"
              color={cardStatus.color}
              data-status-chip={cardStatus.key}
              className="h-5 gap-1 px-2"
            >
              {cardStatus.pulse && (
                <span
                  aria-hidden="true"
                  className="h-1.5 w-1.5 rounded-full bg-current animate-pulse"
                />
              )}
              <Chip.Label className="text-[10px] font-medium">
                {cardStatus.label}
              </Chip.Label>
            </Chip>

            {!!message?.hop_count && (
              <Chip size="sm" variant="soft" color="accent" className="h-5 px-1.5">
                <Chip.Label className="text-[10px]">
                  {fmt(t.rooms.hopBadge, { count: message.hop_count })}
                </Chip.Label>
              </Chip>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-2">
            {usage && usageTotal > 0 && (
              <span
                data-header-token-usage=""
                title={formatUsageTooltip(usage, resolvedLocale.startsWith("zh"))}
                className="hidden items-center gap-1 rounded-md bg-muted/60 px-1.5 py-0.5 text-[11px] tabular-nums text-muted-foreground/85 sm:inline-flex"
              >
                <Database className="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
                <span>
                  {usage.estimated
                    ? `${labels.usageEstimatedPrefix}${formatCompactTokens(usageTotal)} ${labels.usageUnit}`
                    : `${formatCompactTokens(usageTotal)} ${labels.usageUnit}`}
                </span>
              </span>
            )}
            <span className="text-[11px] tabular-nums text-muted-foreground/75">
              {formattedTime}
            </span>
            <ChevronDown
              className={cn(
                "h-4 w-4 shrink-0 text-muted-foreground/75 transition-transform duration-150",
                cardOpen && "rotate-180",
              )}
              aria-hidden="true"
            />
          </div>
        </button>
      </MessageHeader>

      {message && <Direction message={message} deliveries={deliveries} />}

      {/* Expanded content (omitted entirely while collapsed for crisp scannability & speed) */}
      {cardOpen && (
        <MessageContent className="px-5 pb-4 pt-3.5">
          {notice && (
            <div role="status" className="mb-1 text-[11px] text-muted-foreground">
              {notice}
            </div>
          )}

          {canShowWorkRecord && (
            <WorkRecordPill
              roomId={roomId}
              recordKey={item.key}
              streaming={Boolean(stream)}
              messageId={message?.id}
              steps={item.steps}
              onHeightChange={onHeightChange}
            />
          )}

          {replyQuote}

          <MessageResponse isStreaming={Boolean(stream)}>
            {displayedText}
          </MessageResponse>

          {foldable && (
            <button
              type="button"
              onClick={() => setExpanded((prev) => !prev)}
              className="mt-2 inline-flex items-center gap-1 rounded-full bg-muted/60 px-2.5 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
            >
              {expanded ? (
                <>
                  <ChevronUp className="h-3.5 w-3.5" aria-hidden="true" />
                  {labels.collapseMessage}
                </>
              ) : (
                <>
                  <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                  {labels.expandMessage.replace("{lines}", String(lines))}
                </>
              )}
            </button>
          )}

          <AttachmentsBar attachments={attachments} labels={labels} />

          <MessageFooter
            data-message-footer=""
            className="mt-3 gap-x-2.5 gap-y-1 border-t border-border/40 pt-2.5 text-[11px] text-muted-foreground/80 transition-colors hover:text-muted-foreground"
          >
            <div className="flex items-center gap-0.5">{actionButtons}</div>
            {sessionId && (
              <button
                type="button"
                onClick={() => void handleCopySession()}
                title={`${labels.copySession} · ${sessionId}`}
                className="hidden h-5 items-center gap-1 rounded-md bg-muted/60 px-1.5 font-mono text-[10px] text-muted-foreground transition-colors hover:bg-muted hover:text-foreground sm:inline-flex"
              >
                {sessionId.slice(0, 10)}
              </button>
            )}
            {usageBadge}
            <span className="tabular-nums text-muted-foreground/75">
              {formattedTime}
            </span>
          </MessageFooter>

          {!!deliveries?.length && (
            <div className="mt-2.5 flex flex-wrap gap-1.5">
              {deliveries.map((record) => (
                <DeliveryPill
                  key={record.id}
                  record={record}
                  actions={deliveryActions}
                />
              ))}
            </div>
          )}
        </MessageContent>
      )}
    </Message>
  );
});

function Direction({ message, deliveries }: {
  message: ChatMessage;
  deliveries?: readonly DeliveryRecord[];
}) {
  const { t, resolvedLocale } = usePreferences();
  const { direction: labels, control } = getTimelineV2Labels(resolvedLocale);
  const view = roomDirection(message, deliveries);
  const stopped = view.stage === "stopped";
  const purpose = resolvedLocale === "zh-CN"
    ? { message: "发言", question: "提问", progress: "进度", handoff: "移交", answer: "成员答复", final: "最终交付", system: "系统事件" }
    : { message: "Message", question: "Question", progress: "Progress", handoff: "Handoff", answer: "Member answer", final: "Final result", system: "System event" };
  const list = (ids?: string[]) => ids ? ids.join(", ") || labels.none : labels.unknown;
  const action = view.required === undefined ? labels.unknown : view.required ? labels.yes : labels.no;
  return (
    <details data-room-direction="" data-action-required={String(view.required ?? "unknown")}
      data-request-stage={view.stage} data-root-request-stage={view.rootStage}
      className="mx-3 my-1 break-words text-xs text-muted-foreground">
      <summary className="cursor-pointer">
        {message.purpose && <strong>{purpose[message.purpose]} · </strong>}
        {view.actor ?? labels.unknown} → {list(view.targets)} · {labels.stage[view.stage]}
      </summary>
      <div className="mt-1 space-y-1">
        {!view.actor && !view.targets && <div>{labels.noProjection}</div>}
        <div>{labels.replyTo} {view.replyTo ?? labels.unknown} · {labels.actionFor} {list(view.actionFor)}</div>
        {view.pendingFor && <div>{labels.pendingFor} {list(view.pendingFor)}</div>}
        <div>{labels.required} {action} · {labels.claimedNow} {view.claimedNow === undefined
          ? labels.unknown : view.claimedNow ? labels.claimed : labels.unclaimed}</div>
        <div>{labels.request} {view.request ?? labels.unknown} · {labels.turn} {view.turn ?? labels.unknown}</div>
        {message.from_session && <div>{message.from_peer} · {message.from_session}</div>}
        {message.root_request_id && <div>{resolvedLocale === "zh-CN" ? "根请求" : "Root request"} · {message.root_request_id}
          {view.rootStage && <> · {labels.stage[view.rootStage]}</>}</div>}
        {message.parent_turn_id && <div>{resolvedLocale === "zh-CN" ? "父执行" : "Parent turn"} · {message.parent_turn_id}</div>}
        {message.round_id && <div>{resolvedLocale === "zh-CN" ? "讨论轮次" : "Discussion round"} · {message.round_id}</div>}
        {message.return_peer && <div>{resolvedLocale === "zh-CN" ? "回程" : "Return to"} · {[
          message.return_peer, message.return_session, message.return_channel_id, message.return_message_id,
        ].filter(Boolean).join(" · ")}</div>}
        {view.receipts.map(d => {
          const outcome = stopped ? stopStatus(d.status) : undefined;
          return <div key={d.id} data-target-status={d.status} data-stop-status={outcome}>
            {[d.target_peer, d.target_session, d.model, t.rooms.deliveryStatus[d.status] ?? labels.unknown,
              outcome && control.stopStatus[outcome], d.remote_wait_reason || d.wait_reason, d.last_error].filter(Boolean).join(" · ")}
          </div>;
        })}
        {view.missing.map(peer => (
          <div key={peer} data-target-status="unknown" data-stop-status={stopped ? "unconfirmed" : undefined}>
            {peer} · {stopped ? control.stopStatus.unconfirmed : labels.unknown} ({labels.noReceipt})
          </div>
        ))}
      </div>
    </details>
  );
}

function DeliveryPill({
  record,
  actions,
}: {
  record: DeliveryRecord;
  actions: MessageV2Props["actions"];
}) {
  const { t, resolvedLocale } = usePreferences();
  const { online, sleeping } = useDesktop();
  const labels = getTimelineV2Labels(resolvedLocale);
  const { lock } = actions;
  const pending = useSyncExternalStore(
    lock.subscribe,
    lock.getSnapshot,
    lock.getSnapshot,
  );
  const [failure, setFailure] = useState<string | null>(null);

  const canRetry = record.status === "failed" || record.status === "cancelled";
  const canCancel =
    record.status === "queued" ||
    record.status === "waiting_idle" ||
    record.status === "debouncing" ||
    record.status === "dispatched";
  const handler = actions.readOnly ? undefined : canRetry
    ? actions.onRetryDelivery
    : canCancel
      ? actions.onCancelDelivery
      : undefined;
  const disabled = !online || sleeping || pending.has(record.id);
  const waitReason = record.remote_wait_reason || record.wait_reason;

  async function run() {
    if (!handler || disabled || lock.isBusy(record.id)) return;
    setFailure(null);
    try {
      await lock.run(record.id, handler);
    } catch (cause) {
      setFailure(
        cause instanceof Error && cause.message
          ? cause.message
          : labels.actionFailed,
      );
    }
  }

  return (
    <div data-delivery-id={record.id} className="inline-flex flex-col gap-0.5">
      <Chip
        size="sm"
        variant="soft"
        color={DELIVERY_CHIP_COLOR[record.status]}
        className="h-5 gap-1.5 px-2"
        title={
          record.last_error
            ? fmt(t.rooms.deliveryTooltipError, { error: record.last_error })
            : waitReason
              ? fmt(t.rooms.deliveryTooltipWaitReason, { reason: waitReason })
              : fmt(t.rooms.deliveryTooltipAttempts, {
                  attempts: record.attempts,
                })
        }
      >
        <Chip.Label className="text-[10px] font-medium">
          @{record.target_peer} · {t.rooms.deliveryStatus[record.status]}
          {record.model ? ` · ${record.model}` : ""}
        </Chip.Label>
        {handler && (
          <button
            type="button"
            disabled={disabled}
            onClick={() => void run()}
            aria-label={
              canRetry
                ? t.rooms.retryDeliveryTitle
                : t.rooms.cancelDeliveryTitle
            }
            className="inline-flex h-3.5 w-3.5 items-center justify-center rounded-full opacity-75 hover:opacity-100 disabled:opacity-40"
          >
            {canRetry ? (
              <RotateCcw className="h-2.5 w-2.5" aria-hidden="true" />
            ) : (
              <X className="h-2.5 w-2.5" aria-hidden="true" />
            )}
          </button>
        )}
      </Chip>
      {failure && (
        <span role="alert" className="px-1 text-[10px] text-destructive">
          {failure}
        </span>
      )}
    </div>
  );
}
