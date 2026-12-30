import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowDown, X } from "lucide-react";
import { api } from "../../../../api";
import { Button, Dialog, IconButton } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type RouteTarget } from "../../../../runtime";
import type { ChatMessage, MessageSearchHit } from "../../../../types";
import { RoomComposer } from "../../composer";
import { useRoomItems } from "../../stream/view";
import { resolveHit } from "../model";
import { groupDeliveries, type DeliveryActions } from "./DeliveryGroup";
import { MessageItem } from "./MessageItem";
import type { RoomsPageProps, RoomWithWorkspace } from "./RoomsPage";
import { useReadingPosition } from "./reading";
import { roomMessages } from "./messages";
import styles from "./Timeline.module.css";

const extraLabels = {
  en: { missingRoot: "A repository root is required to create a worktree." },
  "zh-CN": { missingRoot: "创建工作树需要仓库根目录。" },
};

type TimelineProps = Pick<RoomsPageProps, "store" | "messages" | "messageRead" |
  "peers" | "peerAvatars" | "sessions" | "deliveries" | "onSendRoomMessage" | "onCreateWorktree"> & {
  room: RoomWithWorkspace;
  replyTo?: ChatMessage;
  onReply: (message: ChatMessage) => void;
  onCancelReply: () => void;
  hit: MessageSearchHit | null;
  actions: DeliveryActions;
  clear: () => void;
};

export function Timeline({
  store, room, messages, messageRead, peers, sessions, peerAvatars, deliveries,
  hit, actions, clear, onSendRoomMessage, onCreateWorktree, replyTo, onReply, onCancelReply,
}: TimelineProps) {
  const roomId = room.id;
  const { route, online, sleeping } = useDesktop();
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
  const composerLocale = resolvedLocale.startsWith("zh") ? "zh" : "en";
  const dock = useRef<HTMLDivElement>(null);
  const reply = useCallback((message: ChatMessage) => {
    onReply(message);
    dock.current?.querySelector("textarea")?.focus();
  }, [onReply]);
  const [expanded, setExpanded] = useState<ChatMessage[] | null>(null);
  const [failedRead, setFailedRead] = useState<{ target?: string; error: Error } | null>(null);
  const scroll = useReadingPosition(roomId, expanded !== null);
  const { restore, jump } = scroll;
  const target = route.tab === "rooms" && (!route.roomId || route.roomId === roomId)
    ? route.messageId : undefined;
  const match = hit?.message.room_id === roomId && hit.message.id === target ? hit : null;
  const failure = failedRead && failedRead.target === target ? failedRead.error : null;
  // R1 keeps one row per ID. The shell's live/current DTO wins over older history.
  const history = useMemo(() => expanded ? [...expanded, ...messages] : messages, [expanded, messages]);
  const items = useRoomItems(store, roomId, history);
  const messagesById = useMemo(() => {
    const byId = new Map<string, ChatMessage>();
    for (const item of items) {
      if (item.kind === "message" && item.message.room_id === roomId) {
        byId.set(item.message.id, item.message);
      }
    }
    return byId;
  }, [items, roomId]);
  const groups = useMemo(() => groupDeliveries(roomId, deliveries), [roomId, deliveries]);
  const selected = target && items.find(item => item.kind === "message" && item.message.id === target);
  const selectedKey = selected ? selected.key : undefined;
  const resolution = match && resolveHit(match, {
    roomId, messages: history, limit: expanded ? 500 : 100, error: failure,
  });
  const loading = messageRead?.status === "loading";
  const needHistory = !expanded && !selected && !loading && !!roomId &&
    (target ? (!resolution || resolution.kind === "expand" || resolution.kind === "error")
      : !!scroll.saved?.expanded);
  const canRead = online && !sleeping;

  // Expansion is a single bounded read for this mounted room, never another poll.
  useEffect(() => {
    if (!needHistory || failure || !canRead) return;
    let current = true;
    void api.listRoomMessages(roomId, 500).then(rows => {
      if (!current) return;
      store.reconcile(roomId, rows);
      setExpanded(rows);
    }).catch(cause => {
      if (current) setFailedRead({ target, error: cause instanceof Error ? cause : new Error(String(cause)) });
    });
    return () => { current = false; };
  }, [roomId, store, needHistory, failure, canRead, target]);

  // Jump once per navigation. Subsequent deltas and work record resizes restore the reader.
  const located = useRef<RouteTarget | null>(null);
  useLayoutEffect(() => {
    if (selectedKey && located.current !== route) {
      located.current = route;
      jump(selectedKey, !!expanded);
    } else {
      restore();
    }
  }, [route, selectedKey, expanded, jump, restore, items]);

  const shared = { peers, sessions, peerAvatars, actions };
  const canReply = canRead && !!onSendRoomMessage;
  const standalone = !selected && resolution?.kind === "standalone" ? resolution.hit : null;
  const readError = messageRead?.status === "error" ? messageRead.error : null;
  const error = (needHistory && failure) || readError;
  return (
    <div className={styles.stage}>
      {(target || error || loading || needHistory || messageRead?.refreshing) &&
        <div className={styles.notice}>
          {error ? <>
            <span role="alert">{error.message} {items.length > 0 && labels.stale}</span>
            <Button disabled={!canRead} onClick={() => {
              if (failure && needHistory) setFailedRead(null);
              else void messageRead?.retry();
            }}>{labels.retry}</Button>
          </> : <span role="status">
            {loading || needHistory ? (canRead ? labels.loading : labels.offline)
              : target && !selected && expanded ? labels.missing
              : selected ? labels.located : labels.refresh}
          </span>}
          {target && <IconButton aria-label={labels.closeHit} title={labels.closeHit} variant="ghost"
            onClick={clear}><X size={15} aria-hidden /></IconButton>}
        </div>}
      <div className={styles.scrollBox}>
        <div className={styles.viewport} ref={scroll.panel} data-room-timeline="" role="region" aria-label={labels.messages}
          tabIndex={0} onScroll={scroll.onScroll}
          onClickCapture={event => {
            if ((event.target as Element).closest("button[aria-expanded],summary")) scroll.remember();
          }}>
          <div ref={scroll.list} className={styles.rows}>
            {items.map(item => <MessageItem
              {...shared} key={item.key} item={item} highlighted={item.key === selectedKey}
              replyTarget={item.kind === "message" && item.message.reply_to?.trim()
                ? messagesById.get(item.message.reply_to.trim()) : undefined}
              onReply={canReply ? reply : undefined}
              onHeightChange={restore}
              deliveries={item.kind === "message" ? groups.get(item.message.id) : undefined}
            />)}
          </div>
          {!items.length && !loading && !error && !needHistory &&
            <p className={styles.empty}>{t.rooms.emptyTitle}</p>}
        </div>
        {scroll.reading && <Button className={styles.follow} onClick={() => scroll.follow(true)}>
          <ArrowDown size={15} aria-hidden />{t.rooms.scrollToBottom}
        </Button>}
      </div>
      {onSendRoomMessage && <div className={styles.composerDock} ref={dock}>
        <RoomComposer room={room} peers={peers} sessions={sessions} locale={composerLocale}
          disabled={!canRead} replyTo={replyTo} onCancelReply={onCancelReply}
          onSend={async payload => {
            await onSendRoomMessage(roomId, {
              from_peer: "human", room_id: roomId, content: payload.content, targets: payload.targets,
              ...(payload.reply_to ? { reply_to: payload.reply_to } : {}),
            });
          }}
          onCreateWorktree={onCreateWorktree && (async payload => {
            const repo_root = payload.repo_root?.trim() || payload.cwd?.trim() || room.default_cwd?.trim() || "";
            if (!repo_root) throw new Error(extraLabels[resolvedLocale].missingRoot);
            return onCreateWorktree({
              repo_root, name: payload.name, ...(payload.branch ? { branch: payload.branch } : {}),
              room_id: payload.room_id ?? roomId, peer_id: payload.peer_id,
            });
          })}
        />
      </div>}
      {standalone && <Dialog open title={fmt(t.rooms.searchResultsHeading, { count: 1 })}
        returnFocusRef={scroll.panel}
        onOpenChange={open => { if (!open) clear(); }}
        footer={<Button onClick={clear}>{labels.closeHit}</Button>}>
        <p className={styles.note}>{labels.limited}</p>
        <MessageItem {...shared}
          item={{ kind: "message", key: standalone.message.id, message: standalone.message }}
          replyTarget={standalone.message.reply_to?.trim()
            ? messagesById.get(standalone.message.reply_to.trim()) : undefined}
          onReply={canReply ? message => { clear(); reply(message); } : undefined}
          deliveries={groups.get(standalone.message.id)} />
      </Dialog>}
    </div>
  );
}
