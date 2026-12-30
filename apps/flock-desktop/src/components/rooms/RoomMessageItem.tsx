import React, { useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  CornerUpLeft,
  ExternalLink,
  HelpCircle,
  RotateCcw,
  Terminal,
  X,
} from "lucide-react";
import { formatTimestamp } from "../../api";
import { getHarnessMeta, getHarnessShortLabel } from "../../harnesses";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { MarkdownLite } from "../memory/MarkdownLite";
import { PeerAvatar } from "../PeerAvatar";
import { WorkRecordPanel } from "../WorkRecordPanel";
import type { ChatMessage, DeliveryRecord, PeerStatusSummary, WorkRecordStep } from "../../types";
import {
  CANCELLABLE_DELIVERY_STATUSES,
  DELIVERY_TONE,
  RETRYABLE_DELIVERY_STATUSES,
  type ReplyQuote,
} from "./types";
import {
  resolvePeerAvatarUrl,
  resolveSenderDisplay,
  shouldFoldMessage,
  truncateFoldedContent,
} from "./utils";

export interface RoomMessageItemProps {
  roomId: string;
  msg: ChatMessage;
  deliveries: DeliveryRecord[];
  quote?: ReplyQuote;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  workRecordSteps?: WorkRecordStep[];
  canReply: boolean;
  groupedWithPrev: boolean;
  highlighted: boolean;
  busyDeliveries: ReadonlySet<string>;
  replyLabel: string;
  onReply: (msg: ChatMessage) => void;
  onCopySession: (sessionId: string) => void;
  onCopyMessage: (content: string) => void;
  onOpenInApp: (peerId: string, sessionId?: string | null) => void;
  onCancelDelivery?: (id: string) => Promise<void>;
  onRetryDelivery?: (id: string) => Promise<void>;
  onDeliveryAction: (id: string, fn?: (deliveryId: string) => Promise<void>) => void;
  onJumpToMessage: (messageId: string) => void;
}

export const RoomMessageItem: React.FC<RoomMessageItemProps> = ({
  roomId,
  msg,
  deliveries,
  quote,
  peers,
  peerAvatars,
  workRecordSteps,
  canReply,
  groupedWithPrev,
  highlighted,
  busyDeliveries,
  replyLabel,
  onReply,
  onCopySession,
  onCopyMessage,
  onOpenInApp,
  onCancelDelivery,
  onRetryDelivery,
  onDeliveryAction,
  onJumpToMessage,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [expanded, setExpanded] = useState(false);
  const [copiedMsg, setCopiedMsg] = useState(false);

  const sender = resolveSenderDisplay(msg.from_peer, peers, t);
  const senderMeta = sender.harnessKind ? getHarnessMeta(sender.harnessKind) : null;
  const quoteSender = quote ? resolveSenderDisplay(quote.from_peer, peers, t) : null;
  const { foldable, lineCount } = shouldFoldMessage(msg.content);
  const displayedText = foldable && !expanded ? truncateFoldedContent(msg.content) : msg.content;

  const handleCopy = () => {
    onCopyMessage(msg.content);
    setCopiedMsg(true);
    window.setTimeout(() => setCopiedMsg(false), 1400);
  };

  return (
    <article
      id={`room-msg-${msg.id}`}
      data-message-id={msg.id}
      data-sender-kind={sender.kind}
      className={`msg-card rooms-msg-card ${sender.isHuman ? "human" : ""} ${sender.isUnknown ? "is-unknown" : ""} ${sender.isSystem ? "is-system" : ""} ${groupedWithPrev ? "is-grouped" : ""} ${highlighted ? "is-highlighted" : ""}`}
    >
      <div className="msg-card-row rooms-msg-row">
        <div className="rooms-msg-avatar-col">
          {!groupedWithPrev && (
            sender.isUnknown ? (
              <span className="peer-avatar rooms-avatar-fallback" title={sender.label} aria-hidden="true">
                <HelpCircle size={15} />
              </span>
            ) : sender.isSystem ? (
              <span className="peer-avatar rooms-avatar-system" title={sender.label} aria-hidden="true">
                <Terminal size={14} />
              </span>
            ) : (
              <PeerAvatar
                peerId={sender.isHuman ? t.rooms.humanSender : sender.rawId}
                harnessKind={sender.harnessKind}
                avatarUrl={resolvePeerAvatarUrl(sender.rawId, peerAvatars, sender.harnessKind)}
                size={32}
                isHuman={sender.isHuman}
              />
            )
          )}
        </div>

        <div className="msg-card-main rooms-msg-main">
          <div className="msg-head rooms-msg-head">
            <div className="msg-sender rooms-msg-sender">
              <span className={`rooms-sender-name ${sender.isUnknown ? "is-unknown" : ""}`}>
                {sender.label}
              </span>
              {sender.isUnknown && (
                <span className="pill slate">{t.rooms.unknownSender}</span>
              )}
              {sender.isSystem && (
                <span className="pill slate">{t.rooms.systemSender}</span>
              )}
              {senderMeta && sender.harnessKind && (
                <span className={`pill ${senderMeta.tone}`}>
                  {getHarnessShortLabel(t, sender.harnessKind)}
                </span>
              )}
              {sender.isRemote && (
                <span className="pill teal">{t.roster.remoteBadge}</span>
              )}
              {msg.from_session && (
                <button
                  type="button"
                  className="pill slate mono msg-session-copy-pill"
                  title={t.sessiongraph.copySessionTooltip}
                  onClick={() => onCopySession(msg.from_session!)}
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

            <div className="msg-head-right rooms-msg-head-right">
              <span className="mono rooms-msg-time">
                {formatTimestamp(msg.created_at, resolvedLocale)}
              </span>

              <div className="rooms-msg-actions">
                <button
                  type="button"
                  className="msg-open-btn rooms-msg-action-btn"
                  title={t.rooms.copyMessage}
                  aria-label={t.rooms.copyMessage}
                  onClick={handleCopy}
                >
                  {copiedMsg ? <Check size={11} /> : <Copy size={11} />}
                </button>
                {sender.kind === "peer" && !sender.isRemote && (
                  <button
                    type="button"
                    className="msg-open-btn rooms-msg-action-btn"
                    title={
                      sender.cliOnly
                        ? t.rooms.openInTerminalTitle
                        : t.rooms.openGuiAppTitle
                    }
                    onClick={() => onOpenInApp(sender.rawId, msg.from_session)}
                  >
                    <ExternalLink size={11} />
                    <span>{t.rooms.openInApp}</span>
                  </button>
                )}
                {canReply && (
                  <button
                    type="button"
                    className="msg-open-btn rooms-msg-action-btn"
                    aria-label={`${replyLabel} ${sender.label}`}
                    onClick={() => onReply(msg)}
                  >
                    {replyLabel}
                  </button>
                )}
              </div>
            </div>
          </div>

          {!sender.isHuman && !sender.isUnknown && !sender.isSystem && msg.from_session && (
            <WorkRecordPanel
              roomId={roomId}
              messageId={msg.id}
              streaming={false}
              steps={workRecordSteps}
            />
          )}

          {quote && quoteSender && (
            <blockquote
              className="room-chat-quote rooms-quote-link"
              onClick={() => onJumpToMessage(quote.message_id)}
              title={t.rooms.jumpToQuoted}
              role="button"
              tabIndex={0}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onJumpToMessage(quote.message_id);
                }
              }}
            >
              <CornerUpLeft size={11} className="rooms-quote-icon" aria-hidden="true" />
              <strong>{quoteSender.label}</strong>{" "}
              <span className="rooms-quote-snippet">{quote.snippet}</span>
            </blockquote>
          )}

          <div className="msg-body rooms-msg-body">
            <MarkdownLite
              text={displayedText}
              className="rooms-markdown"
              copyLabel={t.rooms.copyMessage}
              copiedLabel={t.rooms.copiedMessageToast}
            />
          </div>

          {foldable && (
            <button
              type="button"
              className="rooms-fold-btn"
              onClick={() => setExpanded((prev) => !prev)}
            >
              {expanded ? (
                <>
                  <ChevronUp size={12} />
                  <span>{t.rooms.collapseMessage}</span>
                </>
              ) : (
                <>
                  <ChevronDown size={12} />
                  <span>{fmt(t.rooms.expandMessage, { lines: lineCount })}</span>
                </>
              )}
            </button>
          )}

          {deliveries.length > 0 && (
            <div className="msg-deliveries rooms-deliveries">
              {deliveries.map((d) => {
                const canCancel =
                  Boolean(onCancelDelivery) &&
                  CANCELLABLE_DELIVERY_STATUSES.has(d.status);
                const canRetry =
                  Boolean(onRetryDelivery) &&
                  RETRYABLE_DELIVERY_STATUSES.has(d.status);
                const busy = busyDeliveries.has(d.id);
                const waitReason = d.remote_wait_reason || d.wait_reason || null;
                const isWaiting =
                  d.status === "waiting_idle" || d.status === "remote_waiting";
                const tooltipText = d.last_error
                  ? fmt(t.rooms.deliveryTooltipError, { error: d.last_error })
                  : waitReason
                    ? fmt(t.rooms.deliveryTooltipWaitReason, { reason: waitReason })
                    : fmt(t.rooms.deliveryTooltipAttempts, { attempts: d.attempts });
                const shortReason =
                  isWaiting && waitReason ? ` · ${waitReason.split(":")[0]}` : "";

                return (
                  <span
                    key={d.id}
                    className={`pill ${DELIVERY_TONE[d.status] ?? "slate"} delivery-pill`}
                    title={tooltipText}
                  >
                    <span>
                      → {d.target_peer}: {t.rooms.deliveryStatus[d.status] ?? d.status}
                      {d.status === "remote_waiting" && d.remote_status
                        ? ` (${t.rooms.deliveryStatus[d.remote_status] ?? d.remote_status})`
                        : ""}
                      {d.model ? ` · ${d.model}` : ""}
                      {shortReason}
                    </span>
                    {canCancel && (
                      <button
                        type="button"
                        className="delivery-pill-action"
                        disabled={busy}
                        title={t.rooms.cancelDeliveryTitle}
                        aria-label={t.rooms.cancelDeliveryTitle}
                        onClick={() => onDeliveryAction(d.id, onCancelDelivery)}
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
                        onClick={() => onDeliveryAction(d.id, onRetryDelivery)}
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
};
