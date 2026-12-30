import { memo, useState, useSyncExternalStore } from "react";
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
import { formatTimestamp, isTauriEnv } from "@/api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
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
import { copyToClipboard, openSession } from "../view/session";
import { AttachmentsBar } from "./AttachmentsBar";
import { getTimelineV2Labels } from "./labels";
import { MarkdownContent } from "./MarkdownContent";
import { resolveAvatarUrl, resolveStrictSender } from "./sender";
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

const DELIVERY_BADGE_CLASS: Record<DeliveryStatus, string> = {
  queued: "bg-muted text-muted-foreground border-border",
  waiting_idle:
    "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25",
  debouncing: "bg-muted text-muted-foreground border-border",
  dispatched:
    "bg-blue-500/12 text-blue-600 dark:text-blue-400 border-blue-500/25",
  remote_waiting:
    "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/25",
  delivered:
    "bg-emerald-500/12 text-emerald-700 dark:text-emerald-400 border-emerald-500/25",
  failed:
    "bg-rose-500/12 text-rose-700 dark:text-rose-400 border-rose-500/25",
  cancelled: "bg-muted text-muted-foreground border-border",
};

export interface MessageV2Props {
  item: RoomItem;
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  peerAvatars?: Record<string, string>;
  replyTarget?: ChatMessage;
  highlighted?: boolean;
  deliveries?: readonly DeliveryRecord[];
  actions: DeliveryActions;
  onReply?: (message: ChatMessage) => void;
  onJumpToMessage?: (messageId: string) => void;
  onHeightChange?: (change: WorkRecordHeightChange) => void;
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
  highlighted = false,
  deliveries,
  actions,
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

  const message = item.kind === "message" ? item.message : undefined;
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
  const replyToId = message?.reply_to?.trim() || "";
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
    !sender.isRemote &&
    sender.harnessKind !== "cloud" &&
    (isTauriEnv() || Boolean(sessionId));

  const replyTargetSender = replyTarget
    ? resolveStrictSender(
        replyTarget.from_peer,
        peers,
        labels,
        t.rooms.humanSender,
      )
    : null;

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

  const replyQuote = replyToId ? (
    <button
      type="button"
      onClick={() => {
        if (replyTarget && onJumpToMessage) onJumpToMessage(replyTarget.id);
      }}
      disabled={!replyTarget || !onJumpToMessage}
      title={replyTarget ? labels.searchLocate : replyToId}
      className={cn(
        "mb-1.5 inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-lg bg-muted/60 px-2.5 py-1 text-left text-xs text-muted-foreground transition-colors",
        replyTarget &&
          onJumpToMessage &&
          "cursor-pointer hover:bg-primary/10 hover:text-foreground",
      )}
    >
      <CornerUpLeft className="h-3 w-3 shrink-0 opacity-75" aria-hidden="true" />
      {replyTarget && replyTargetSender ? (
        <span className="min-w-0 truncate">
          <strong className="font-semibold text-foreground/85">
            {replyTargetSender.label}
          </strong>{" "}
          {quoteSnippet(replyTarget.content)}
        </span>
      ) : (
        <span className="truncate font-mono text-[11px]">
          {replyToId.slice(0, 12)}
          {replyToId.length > 12 ? "…" : ""}
        </span>
      )}
    </button>
  ) : null;

  const actionButtons = (
    <>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        aria-label={labels.copyMessage}
        title={labels.copyMessage}
        onClick={() => void handleCopyMessage()}
        className="h-6 w-6 rounded-md p-0 text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
      >
        {copiedMsg ? (
          <Check className="h-3.5 w-3.5 text-emerald-500" aria-hidden="true" />
        ) : (
          <Copy className="h-3.5 w-3.5" aria-hidden="true" />
        )}
      </Button>
      {canOpenLocal && (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={opening}
          aria-label={labels.openInApp}
          title={labels.openInApp}
          onClick={() => void handleOpen()}
          className="h-6 gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
        >
          <ExternalLink className="h-3 w-3" aria-hidden="true" />
          <span className="hidden sm:inline">{labels.openInApp}</span>
        </Button>
      )}
      {message && onReply && (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          aria-label={`${labels.reply} ${sender.label}`}
          title={labels.reply}
          onClick={() => onReply(message)}
          className="h-6 gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground/80 hover:bg-muted/70 hover:text-foreground"
        >
          <Reply className="h-3 w-3" aria-hidden="true" />
          <span className="hidden sm:inline">{labels.reply}</span>
        </Button>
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
      <article
        data-row-key={item.key}
        data-message-id={message?.id}
        data-sender-kind="human"
        data-highlighted={highlighted || undefined}
        tabIndex={-1}
        className={cn(
          "group/msg flex w-full min-w-0 flex-col items-end gap-1 rounded-2xl px-1 py-1 transition-all outline-none",
          highlighted && "ring-2 ring-primary/45 bg-primary/5",
        )}
      >
        <div className="flex max-w-[82%] min-w-0 flex-col items-end">
          {replyQuote}
          <div className="min-w-0 max-w-full rounded-2xl rounded-tr-md bg-gradient-to-br from-[#4f5ee8]/12 to-[#a855f7]/10 px-4 py-2.5 text-foreground shadow-[0_1px_2px_rgba(15,23,42,0.04)] dark:from-[#4f5ee8]/22 dark:to-[#a855f7]/18">
            <MarkdownContent
              text={displayedText}
              copyLabel={labels.copyMessage}
              copiedLabel={labels.copied}
              className="text-[14.5px] leading-[1.6]"
            />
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
          </div>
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
                actions={actions}
              />
            ))}
          </div>
        )}
      </article>
    );
  }

  // Card-separated AI replies (and subtle muted cards for system/unknown notices)
  return (
    <article
      data-row-key={item.key}
      data-message-id={message?.id}
      data-sender-kind={sender.kind}
      data-ai-card={isAiReply ? "true" : undefined}
      data-streaming={Boolean(stream) || undefined}
      data-highlighted={highlighted || undefined}
      tabIndex={-1}
      className={cn(
        "group/msg relative min-w-0 max-w-full rounded-2xl transition-all duration-150 outline-none",
        isAiReply
          ? "border border-border/70 bg-card/95 px-4 py-3.5 shadow-[0_1px_3px_rgba(15,23,42,0.05)] hover:border-border dark:border-border/75 dark:bg-card/90 dark:shadow-[0_2px_8px_rgba(0,0,0,0.22)]"
          : "border border-border/55 bg-muted/40 px-4 py-3",
        stream && "border-primary/35 shadow-[0_2px_12px_rgba(79,94,232,0.10)]",
        highlighted && "border-primary/45 ring-2 ring-primary/45",
      )}
    >
      {/* Single-line identity signature header */}
      <header className="mb-2.5 flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-border/40 pb-2">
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
            <Badge variant="outline" className="h-5 rounded-md px-1.5 text-[10px]">
              {labels.unknownSender}
            </Badge>
          )}
          {sender.isSystem && (
            <Badge variant="secondary" className="h-5 rounded-md px-1.5 text-[10px]">
              {labels.systemSender}
            </Badge>
          )}
          {sender.harnessKind &&
            sender.harnessKind !== "remote" &&
            !sender.isSystem &&
            !sender.isUnknown && (
              <Badge
                variant="secondary"
                className="h-5 rounded-md px-1.5 text-[10px] font-medium"
              >
                {getHarnessShortLabel(t, sender.harnessKind)}
              </Badge>
            )}
          {sender.isRemote && (
            <Badge
              variant="outline"
              className="h-5 rounded-md border-teal-500/30 bg-teal-500/10 px-1.5 text-[10px] text-teal-700 dark:text-teal-300"
            >
              {t.roster.remoteBadge}
            </Badge>
          )}
          {stream && (
            <Badge
              variant="outline"
              className="h-5 gap-1 rounded-full border-blue-500/30 bg-blue-500/10 px-2 text-[10px] text-blue-600 dark:text-blue-400"
            >
              <span
                aria-hidden="true"
                className="h-1.5 w-1.5 rounded-full bg-blue-500 animate-pulse"
              />
              {t.rooms.streaming}
            </Badge>
          )}
          {!!message?.hop_count && (
            <Badge
              variant="outline"
              className="h-5 rounded-md border-primary/30 bg-primary/8 px-1.5 text-[10px] text-primary"
            >
              {fmt(t.rooms.hopBadge, { count: message.hop_count })}
            </Badge>
          )}
          {sessionId && (
            <button
              type="button"
              onClick={() => void handleCopySession()}
              title={`${labels.copySession} · ${sessionId}`}
              className="hidden sm:inline-flex h-5 items-center gap-1 rounded-md bg-muted/60 px-1.5 font-mono text-[10px] text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
            >
              {sessionId.slice(0, 10)}
            </button>
          )}
        </div>
      </header>

      {/* Content indented subtly to sit cleanly beneath the narrative header */}
      <div className="min-w-0 max-w-full pl-0 sm:pl-8">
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

        <MarkdownContent
          text={displayedText}
          copyLabel={labels.copyMessage}
          copiedLabel={labels.copied}
        />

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

        <footer
          data-message-footer=""
          className="mt-3 flex flex-wrap items-center gap-x-2.5 gap-y-1 border-t border-border/40 pt-2 text-[11px] text-muted-foreground/80 transition-colors hover:text-muted-foreground"
        >
          <div className="flex items-center gap-0.5">{actionButtons}</div>
          {usageBadge}
          <span className="tabular-nums text-muted-foreground/75">
            {formatTimestamp(timestamp, resolvedLocale)}
          </span>
        </footer>

        {!!deliveries?.length && (
          <div className="mt-2.5 flex flex-wrap gap-1.5">
            {deliveries.map((record) => (
              <DeliveryPill
                key={record.id}
                record={record}
                actions={actions}
              />
            ))}
          </div>
        )}
      </div>
    </article>
  );
});

function DeliveryPill({
  record,
  actions,
}: {
  record: DeliveryRecord;
  actions: DeliveryActions;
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
  const handler = canRetry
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
      <Badge
        variant="outline"
        className={cn(
          "h-5 gap-1.5 rounded-full px-2 text-[10px] font-medium",
          DELIVERY_BADGE_CLASS[record.status],
        )}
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
        <span>
          @{record.target_peer} · {t.rooms.deliveryStatus[record.status]}
          {record.model ? ` · ${record.model}` : ""}
        </span>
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
      </Badge>
      {failure && (
        <span role="alert" className="px-1 text-[10px] text-destructive">
          {failure}
        </span>
      )}
    </div>
  );
}
