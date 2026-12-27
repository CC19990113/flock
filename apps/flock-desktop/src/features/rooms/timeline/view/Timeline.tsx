import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowDown, X } from "lucide-react";
import { api } from "../../../../api";
import { Button, Dialog, IconButton } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type RouteTarget } from "../../../../runtime";
import type { ChatMessage, MessageSearchHit } from "../../../../types";
import { useRoomItems } from "../../stream/view";
import { resolveHit } from "../model";
import { groupDeliveries, type DeliveryActions } from "./DeliveryGroup";
import { MessageItem } from "./MessageItem";
import type { RoomsPageProps } from "./RoomsPage";
import { useReadingPosition } from "./reading";
import { roomMessages } from "./messages";
import styles from "./Timeline.module.css";

type TimelineProps = Pick<RoomsPageProps, "store" | "selectedRoomId" | "messages" | "messageRead" |
  "peers" | "peerAvatars" | "sessions" | "deliveries"> & {
  hit: MessageSearchHit | null;
  actions: DeliveryActions;
  clear: () => void;
};

export function Timeline({
  store, selectedRoomId: roomId, messages, messageRead, peers, sessions, peerAvatars, deliveries,
  hit, actions, clear,
}: TimelineProps) {
  const { route, online, sleeping } = useDesktop();
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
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
              onHeightChange={restore}
              deliveries={item.kind === "message" ? groups.get(item.message.id) : undefined}
            />)}
          </div>
          {!items.length && !loading && !error && !needHistory &&
            <p className={styles.empty}>{t.rooms.emptyTitle}</p>}
        </div>
        {scroll.reading && <Button className={styles.follow} onClick={scroll.follow}>
          <ArrowDown size={15} aria-hidden />{t.rooms.scrollToBottom}
        </Button>}
      </div>
      {standalone && <Dialog open title={fmt(t.rooms.searchResultsHeading, { count: 1 })}
        returnFocusRef={scroll.panel}
        onOpenChange={open => { if (!open) clear(); }}
        footer={<Button onClick={clear}>{labels.closeHit}</Button>}>
        <p className={styles.note}>{labels.limited}</p>
        <MessageItem {...shared}
          item={{ kind: "message", key: standalone.message.id, message: standalone.message }}
          deliveries={groups.get(standalone.message.id)} />
      </Dialog>}
    </div>
  );
}
