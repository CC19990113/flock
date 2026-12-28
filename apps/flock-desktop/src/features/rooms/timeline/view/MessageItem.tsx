import { memo, useState } from "react";
import { Copy, ExternalLink, Paperclip, Reply } from "lucide-react";
import { formatTimestamp, isTauriEnv } from "../../../../api";
import { Badge, Button, PeerIdentity } from "../../../../components/ui";
import { getHarnessMeta, getHarnessShortLabel, resolvePeerHarnessKind } from "../../../../harnesses";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { LegacyPageProps } from "../../../../runtime";
import type { ChatMessage, DeliveryRecord } from "../../../../types";
import { getComposerMessages } from "../../composer";
import { WorkRecord, type WorkRecordHeightChange } from "../../record/view";
import type { RoomItem } from "../../stream/view";
import { DeliveryGroup, type DeliveryActions } from "./DeliveryGroup";
import { copyToClipboard, openSession } from "./session";
import { roomMessages } from "./messages";
import styles from "./Timeline.module.css";

export type MessageItemProps = Pick<LegacyPageProps["rooms"], "peers" | "sessions" | "peerAvatars"> & {
  item: RoomItem;
  replyTarget?: ChatMessage;
  onReply?: (message: ChatMessage) => void;
  highlighted?: boolean;
  deliveries?: readonly DeliveryRecord[];
  actions: DeliveryActions;
  onHeightChange?: (change: WorkRecordHeightChange) => void;
};

function quoteSnippet(content: string) {
  const line = content.replace(/\s+/g, " ").trim();
  return line.length > 160 ? line.slice(0, 159) + "…" : line;
}

export const MessageItem = memo(function MessageItem({
  item, peers, sessions, peerAvatars, deliveries, actions, highlighted, onHeightChange, replyTarget, onReply,
}: MessageItemProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
  const composerLocale = resolvedLocale.startsWith("zh") ? "zh" : "en";
  const [notice, setNotice] = useState("");
  const [opening, setOpening] = useState(false);
  const message = item.kind === "message" ? item.message : undefined;
  const replyToId = message?.reply_to?.trim();
  const stream = item.kind === "stream" ? item.stream : undefined;
  const peerId = item.kind === "message" ? item.message.from_peer : item.stream.peer_id;
  const roomId = item.kind === "message" ? item.message.room_id : item.stream.room_id;
  const session = stream?.session_id ?? message?.from_session;
  const sessionId = typeof session === "string" ? session : undefined;
  const attachments = Array.isArray(message?.attachments)
    ? message.attachments.filter(file => file && typeof file.name === "string") : [];
  const peer = peers.find(p => p.id === peerId);
  const human = peerId === "human";
  const kind = human ? null : resolvePeerHarnessKind(peerId, peers);
  const local = !human && (!peer || peer.endpoint.kind === "local") && kind !== "cloud";
  const avatar = peerAvatars?.[peerId] ?? (kind && peerAvatars?.[getHarnessMeta(kind).defaultPeerId]);
  const time = stream?.updated_at ?? message?.created_at;
  const canRead = !human && (sessionId || stream || item.steps?.length);
  async function open() {
    setOpening(true);
    try {
      setNotice(await openSession(peerId, sessionId, peers, sessions, t.rooms, labels.copyFailed));
    } finally {
      setOpening(false);
    }
  }

  return (
    <article className={styles.item} data-row-key={item.key} data-message-id={message?.id}
      data-streaming={!!stream} data-highlighted={highlighted || undefined} tabIndex={-1}>
      <header className={styles.line}>
        <PeerIdentity
          peerId={peerId} name={human ? t.rooms.humanSender : "@" + peerId}
          avatarUrl={avatar || undefined} harnessKind={kind} isHuman={human}
          detail={kind ? getHarnessShortLabel(t, kind) : undefined}
        />
        {peer?.endpoint.kind === "remote" && <Badge>{t.roster.remoteBadge}</Badge>}
        {stream && <Badge tone="info">{t.rooms.streaming}</Badge>}
        {!!message?.hop_count && <Badge>{fmt(t.rooms.hopBadge, { count: message.hop_count })}</Badge>}
        <span className={styles.time}>{formatTimestamp(typeof time === "number" && Number.isFinite(time) ? time : 0, resolvedLocale)}</span>
        {sessionId && <Button
          variant="ghost" aria-label={t.sessiongraph.copySessionTooltip + " " + sessionId}
          title={t.sessiongraph.copySessionTooltip + " · " + sessionId}
          onClick={async () => setNotice(await copyToClipboard(sessionId)
            ? t.rooms.copiedSessionToast : labels.copyFailed)}
        ><Copy size={15} aria-hidden /><code>{sessionId.slice(0, 12)}</code></Button>}
        {local && (isTauriEnv() || sessionId) && <Button
          variant="ghost" busy={opening} onClick={() => void open()}
          title={peer?.permissions.dispatch_preference === "cli_only"
            ? t.rooms.openInTerminalTitle : t.rooms.openGuiAppTitle}
        ><ExternalLink size={14} aria-hidden />{t.rooms.openInApp}</Button>}
        {message && onReply && <Button variant="ghost" className={styles.reply}
          onClick={() => onReply(message)}>
          <Reply size={14} aria-hidden />{getComposerMessages(composerLocale).reply}
        </Button>}
      </header>
      {notice && <div role="status" className={styles.note}>{notice}</div>}
      {canRead ? <WorkRecord
        roomId={roomId} recordKey={item.key} streaming={!!stream} messageId={message?.id}
        steps={item.steps} onHeightChange={onHeightChange}
      /> : null}
      {replyToId && <blockquote className={styles.quote} title={replyTarget ? undefined : replyToId}>
        {replyTarget
          ? <><strong>@{replyTarget.from_peer}</strong>{" "}{quoteSnippet(replyTarget.content)}</>
          : `↩ ${replyToId.slice(0, 12)}${replyToId.length > 12 ? "…" : ""}`}
      </blockquote>}
      <div className={styles.body}>{stream?.text ?? message?.content}</div>
      {!!attachments.length && <details>
        <summary><Paperclip size={14} aria-hidden /> {labels.attachments} ({attachments.length})</summary>
        {attachments.map((file, index) => (
          <div key={index}><strong>{file.name}</strong> {file.mime_type}
            {file.text && <div className={styles.body}>{file.text}</div>}
          </div>
        ))}
      </details>}
      {!!deliveries?.length && <DeliveryGroup records={deliveries} actions={actions} />}
    </article>
  );
});
