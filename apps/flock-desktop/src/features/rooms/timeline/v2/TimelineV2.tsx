import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MutableRefObject,
  type ReactNode,
} from "react";
import { Loader2, Sparkles, X } from "lucide-react";
import { Button } from "@heroui/react";
import { api } from "@/api";
import {
  Conversation,
  ConversationContent,
  ConversationScrollButton,
  useStickToBottomContext,
} from "@/components/ai-elements";
import { formatDateDivider, getDateBucketKey } from "@/components/rooms/utils";
import {
  DialogRoot,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/Dialog";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import { useDesktop, type Resource, type RouteTarget } from "@/runtime";
import type {
  ChatMessage,
  DeliveryRecord,
  MessageSearchHit,
  PeerStatusSummary,
  Room,
  SessionRef,
} from "@/types";
import {
  RoomApprovalList,
  type ResolveApprovalHandler,
  type RoomApproval,
} from "../../approvals";
import { useRoomItems, type RoomStore } from "../../stream/view";
import { resolveHit } from "../model";
import { groupDeliveries, type DeliveryActions } from "../view/DeliveryGroup";
import { useReadingPosition } from "../view/reading";
import { openSession } from "../view/session";
import { getTimelineV2Labels } from "./labels";
import { MessageV2 } from "./MessageV2";
import { SearchOverlay } from "./SearchOverlay";

type ReadStatus = Pick<Resource<unknown>, "status" | "refreshing" | "error" | "retry">;

export interface TimelineV2Props {
  store: RoomStore;
  room: Room;
  rooms?: Room[];
  messages: ChatMessage[];
  messageRead?: ReadStatus;
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  peerAvatars?: Record<string, string>;
  approvals?: readonly RoomApproval[];
  onResolveApproval?: ResolveApprovalHandler;
  actions: DeliveryActions;
  hit?: MessageSearchHit | null;
  onHit?: (hit: MessageSearchHit) => void;
  onClearHit?: () => void;
  onReply?: (message: ChatMessage) => void;
  /** Controlled search bar open state (defaults to collapsed). */
  searchOpen?: boolean;
  onSearchOpenChange?: (open: boolean) => void;
  /** Hide the internal sticky search pill when hosted inside a workspace with its own TitleBar search trigger. */
  hideSearchOverlay?: boolean;
  /** Optional composer node docked directly beneath at strictly matching max-w-[800px]. */
  composer?: ReactNode;
  className?: string;
}

export function TimelineV2({
  store,
  room,
  rooms,
  messages,
  messageRead,
  deliveries,
  peers,
  sessions,
  peerAvatars,
  approvals = [],
  onResolveApproval,
  actions,
  hit = null,
  onHit,
  onClearHit,
  onReply,
  searchOpen,
  onSearchOpenChange,
  hideSearchOverlay = false,
  composer,
  className,
}: TimelineV2Props) {
  const roomId = room.id;
  const { route, online, sleeping, navigate } = useDesktop();
  const { t, resolvedLocale } = usePreferences();
  const labels = getTimelineV2Labels(resolvedLocale);
  const canInteract = online && !sleeping;

  const [expanded, setExpanded] = useState<ChatMessage[] | null>(null);
  const [failedRead, setFailedRead] = useState<{
    target?: string;
    error: Error;
  } | null>(null);
  const [localHighlight, setLocalHighlight] = useState<string | null>(null);
  const highlightTimer = useRef<ReturnType<typeof setTimeout> | undefined>(
    undefined,
  );
  const [newMessageCount, setNewMessageCount] = useState(0);

  const scroll = useReadingPosition(roomId, expanded !== null);
  const { restore, jump } = scroll;
  const stopStickRef = useRef<(() => void) | null>(null);

  const routeTarget =
    route.tab === "rooms" && (!route.roomId || route.roomId === roomId)
      ? route.messageId
      : undefined;
  const match =
    hit?.message.room_id === roomId && hit.message.id === routeTarget
      ? hit
      : null;
  const failure =
    failedRead && failedRead.target === routeTarget ? failedRead.error : null;

  const history = useMemo(
    () => (expanded ? [...expanded, ...messages] : messages),
    [expanded, messages],
  );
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

  const itemKeyByMessageId = useMemo(() => {
    const byId = new Map<string, string>();
    for (const item of items) {
      if (item.kind === "message") {
        byId.set(item.message.id, item.key);
      }
    }
    return byId;
  }, [items]);

  const groups = useMemo(
    () => groupDeliveries(roomId, deliveries),
    [roomId, deliveries],
  );

  // Track new messages arriving while reader is scrolled up
  const prevCountRef = useRef(items.length);
  useEffect(() => {
    const prev = prevCountRef.current;
    prevCountRef.current = items.length;
    if (!scroll.reading) {
      setNewMessageCount(0);
    } else if (items.length > prev) {
      setNewMessageCount((count) => count + (items.length - prev));
    }
  }, [items.length, scroll.reading]);

  const selected =
    routeTarget &&
    items.find(
      (item) => item.kind === "message" && item.message.id === routeTarget,
    );
  const selectedKey = selected ? selected.key : undefined;
  const resolution =
    match &&
    resolveHit(match, {
      roomId,
      messages: history,
      limit: expanded ? 500 : 100,
      error: failure,
    });
  const loading = messageRead?.status === "loading";
  const needHistory =
    !expanded &&
    !selected &&
    !loading &&
    Boolean(roomId) &&
    (routeTarget
      ? !resolution ||
        resolution.kind === "expand" ||
        resolution.kind === "error"
      : Boolean(scroll.saved?.expanded));

  useEffect(() => {
    if (!needHistory || failure || !canInteract) return;
    let active = true;
    void api
      .listRoomMessages(roomId, 500)
      .then((rows) => {
        if (!active) return;
        store.reconcile(roomId, rows);
        setExpanded(rows);
      })
      .catch((cause) => {
        if (active) {
          setFailedRead({
            target: routeTarget,
            error: cause instanceof Error ? cause : new Error(String(cause)),
          });
        }
      });
    return () => {
      active = false;
    };
  }, [roomId, store, needHistory, failure, canInteract, routeTarget]);

  const locatedRef = useRef<RouteTarget | null>(null);
  useLayoutEffect(() => {
    if (selectedKey && locatedRef.current !== route) {
      locatedRef.current = route;
      stopStickRef.current?.();
      jump(selectedKey, Boolean(expanded));
    } else if (scroll.reading) {
      stopStickRef.current?.();
      restore();
    }
  }, [route, selectedKey, expanded, jump, restore, items, scroll.reading]);

  useEffect(() => () => clearTimeout(highlightTimer.current), []);

  const handleJumpToMessage = useCallback(
    (messageId: string) => {
      const key = itemKeyByMessageId.get(messageId);
      if (!key) return;
      stopStickRef.current?.();
      jump(key, Boolean(expanded));
      setLocalHighlight(key);
      clearTimeout(highlightTimer.current);
      highlightTimer.current = setTimeout(() => setLocalHighlight(null), 2200);
    },
    [itemKeyByMessageId, jump, expanded],
  );

  const handleFollow = useCallback(() => {
    setNewMessageCount(0);
    scroll.follow(false);
  }, [scroll]);

  const handleSearchHit = useCallback(
    (searchHit: MessageSearchHit) => {
      if (onHit) {
        onHit(searchHit);
      } else {
        navigate({
          tab: "rooms",
          roomId: searchHit.message.room_id,
          messageId: searchHit.message.id,
        });
      }
    },
    [onHit, navigate],
  );

  const handleOpenApprovalApp = useCallback(
    (peerId: string, sessionId?: string | null) => {
      void openSession(
        peerId,
        sessionId,
        peers,
        sessions,
        t.rooms,
        labels.copyFailed,
      );
    },
    [peers, sessions, t.rooms, labels.copyFailed],
  );

  const readError = messageRead?.status === "error" ? messageRead.error : null;
  const error = (needHistory && failure) || readError;
  const standalone =
    !selected && resolution?.kind === "standalone" ? resolution.hit : null;
  const allRooms = rooms ?? [room];

  const hasRoomApprovals = useMemo(
    () => approvals.some((a) => a.room_id === roomId),
    [approvals, roomId],
  );

  return (
    <div
      data-timeline-v2=""
      className={cn(
        "relative flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background",
        className,
      )}
    >
      {/* Floating default-collapsed search bar anchored top-right/center */}
      {!hideSearchOverlay && (
        <div className="pointer-events-none sticky top-0 z-20 flex w-full justify-center px-4 pt-2">
          <div className="pointer-events-auto flex w-full max-w-[800px] justify-end">
            <SearchOverlay
              rooms={allRooms}
              roomId={roomId}
              peers={peers}
              open={searchOpen}
              onOpenChange={onSearchOpenChange}
              onHit={handleSearchHit}
            />
          </div>
        </div>
      )}

      {/* Scrollable AI Elements Conversation with zero-height overlay status pill */}
      <div className="relative flex min-h-0 flex-1 flex-col">
        {(routeTarget ||
          error ||
          (loading && items.length === 0) ||
          needHistory) && (
          <div className="pointer-events-none absolute inset-x-0 top-2 z-20 flex justify-center px-4">
            <div className="pointer-events-auto flex w-full max-w-[800px] items-center justify-between gap-2 rounded-xl border border-border/80 bg-card px-3 py-1.5 text-xs shadow-sm">
              {error ? (
                <>
                  <span role="alert" className="min-w-0 flex-1 truncate text-destructive">
                    {error.message} {items.length > 0 && labels.stale}
                  </span>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    isDisabled={!canInteract}
                    onPress={() => {
                      if (failure && needHistory) setFailedRead(null);
                      else void messageRead?.retry();
                    }}
                    className="h-6 px-2 text-[11px]"
                  >
                    {labels.retry}
                  </Button>
                </>
              ) : (
                <span
                  role="status"
                  className="flex min-w-0 flex-1 items-center gap-1.5 text-muted-foreground"
                >
                  {(loading || needHistory) && canInteract && (
                    <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
                  )}
                  <span className="truncate">
                    {loading || needHistory
                      ? canInteract
                        ? labels.loading
                        : labels.offline
                      : routeTarget && !selected && expanded
                        ? labels.missing
                        : selected
                          ? labels.located
                          : labels.refreshing}
                  </span>
                </span>
              )}
              {routeTarget && onClearHit && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  isIconOnly
                  aria-label={labels.closeHit}
                  onPress={onClearHit}
                  className="h-6 w-6 min-w-6 p-0 text-muted-foreground hover:text-foreground"
                >
                  <X className="h-3.5 w-3.5" aria-hidden="true" />
                </Button>
              )}
            </div>
          </div>
        )}

        <Conversation
          initial="instant"
          resize="instant"
          className="min-h-0 flex-1"
        >
          <ConversationReadingBridge
            panelRef={scroll.panel}
            listRef={scroll.list}
            ariaLabel={labels.messages}
            reading={scroll.reading}
            onScroll={scroll.onScroll}
            onRemember={scroll.remember}
            stopStickRef={stopStickRef}
          />
          <ConversationContent
            scrollClassName="px-4"
            className="max-w-[800px] gap-3.5 px-0 pb-12 pt-3"
          >
            {items.map((item, index) => {
              const currentTs =
                item.kind === "message"
                  ? item.message.created_at
                  : item.stream.updated_at;
              const prevItem = index > 0 ? items[index - 1] : null;
              const prevTs = prevItem
                ? prevItem.kind === "message"
                  ? prevItem.message.created_at
                  : prevItem.stream.updated_at
                : null;
              const dateKey =
                typeof currentTs === "number" && Number.isFinite(currentTs)
                  ? getDateBucketKey(currentTs)
                  : null;
              const prevDateKey =
                prevTs !== null && Number.isFinite(prevTs)
                  ? getDateBucketKey(prevTs)
                  : null;
              const showDivider = dateKey !== null && dateKey !== prevDateKey;
              const replyToId =
                item.kind === "message" ? item.message.reply_to?.trim() : "";

              return (
                <Fragment key={item.key}>
                  {showDivider && (
                    <div
                      role="separator"
                      className="my-2 flex items-center gap-3 select-none"
                    >
                      <span className="h-px flex-1 bg-border/60" />
                      <span className="rounded-full bg-muted/60 px-2.5 py-0.5 text-[11px] font-medium text-muted-foreground">
                        {formatDateDivider(currentTs, resolvedLocale, t)}
                      </span>
                      <span className="h-px flex-1 bg-border/60" />
                    </div>
                  )}
                  <MessageV2
                    item={item}
                    peers={peers}
                    sessions={sessions}
                    peerAvatars={peerAvatars}
                    highlighted={
                      item.key === selectedKey || item.key === localHighlight
                    }
                    replyTarget={
                      replyToId ? messagesById.get(replyToId) : undefined
                    }
                    deliveries={
                      item.kind === "message"
                        ? groups.get(item.message.id)
                        : undefined
                    }
                    actions={actions}
                    onReply={canInteract ? onReply : undefined}
                    onJumpToMessage={handleJumpToMessage}
                    onHeightChange={restore}
                  />
                </Fragment>
              );
            })}

            {/* Inline room approval cards (blue-dot closed loop) */}
            {hasRoomApprovals && (
              <RoomApprovalList
                roomId={roomId}
                approvals={approvals}
                peers={peers}
                peerAvatars={peerAvatars}
                disabled={!canInteract}
                onResolveApproval={onResolveApproval}
                onOpenInApp={handleOpenApprovalApp}
                className="pt-2"
              />
            )}

            {/* Empty state */}
            {items.length === 0 &&
              !hasRoomApprovals &&
              !loading &&
              !error &&
              !needHistory && (
                <div className="mx-auto flex h-full min-h-[260px] max-w-[800px] flex-col items-center justify-center gap-2 text-center">
                  <span className="flex h-11 w-11 items-center justify-center rounded-2xl bg-gradient-to-br from-[#4f5ee8]/15 to-[#a855f7]/15 text-primary">
                    <Sparkles className="h-5 w-5" aria-hidden="true" />
                  </span>
                  <p className="text-sm font-medium text-foreground">
                    {labels.emptyTitle}
                  </p>
                  <p className="max-w-sm text-xs text-muted-foreground">
                    {labels.emptyHint}
                  </p>
                </div>
              )}
          </ConversationContent>

          <ConversationScrollButton
            label={labels.scrollToBottom}
            unreadCount={newMessageCount}
            onPress={handleFollow}
          />
        </Conversation>
      </div>

      {/* Composer dock strictly aligned to max-w-[800px] */}
      {composer && (
        <div className="w-full shrink-0 px-4 pb-4 pt-1">
          <div className="mx-auto w-full max-w-[800px]">{composer}</div>
        </div>
      )}

      {/* Standalone search hit fallback dialog */}
      <DialogRoot
        open={standalone !== null}
        onOpenChange={(open) => {
          if (!open) onClearHit?.();
        }}
      >
        <DialogContent className="max-w-2xl">
          <DialogHeader>
            <DialogTitle>{labels.located}</DialogTitle>
          </DialogHeader>
          <p className="text-xs text-muted-foreground">{labels.limited}</p>
          {standalone && (
            <MessageV2
              item={{
                kind: "message",
                key: standalone.message.id,
                message: standalone.message,
              }}
              peers={peers}
              sessions={sessions}
              peerAvatars={peerAvatars}
              replyTarget={
                standalone.message.reply_to?.trim()
                  ? messagesById.get(standalone.message.reply_to.trim())
                  : undefined
              }
              deliveries={groups.get(standalone.message.id)}
              actions={actions}
              onReply={
                canInteract && onReply
                  ? (msg) => {
                      onClearHit?.();
                      onReply(msg);
                    }
                  : undefined
              }
            />
          )}
          <DialogFooter>
            <Button type="button" variant="primary" onPress={onClearHit}>
              {labels.closeHit}
            </Button>
          </DialogFooter>
        </DialogContent>
      </DialogRoot>
    </div>
  );
}

/**
 * Bridges `use-stick-to-bottom` scroll/content refs into `useReadingPosition`
 * and marks the actual scrollable viewport with `data-room-timeline=""`.
 */
function ConversationReadingBridge({
  panelRef,
  listRef,
  ariaLabel,
  reading,
  onScroll,
  onRemember,
  stopStickRef,
}: {
  panelRef: MutableRefObject<HTMLDivElement | null>;
  listRef: MutableRefObject<HTMLDivElement | null>;
  ariaLabel: string;
  reading: boolean;
  onScroll: () => void;
  onRemember: () => void;
  stopStickRef: MutableRefObject<(() => void) | null>;
}) {
  const { scrollRef, contentRef, stopScroll } = useStickToBottomContext();

  useLayoutEffect(() => {
    stopStickRef.current = stopScroll;
    return () => {
      if (stopStickRef.current === stopScroll) {
        stopStickRef.current = null;
      }
    };
  }, [stopScroll, stopStickRef]);

  useLayoutEffect(() => {
    if (reading) stopScroll();
  }, [reading, stopScroll]);

  useLayoutEffect(() => {
    const scrollEl = scrollRef.current as HTMLDivElement | null;
    const contentEl = contentRef.current as HTMLDivElement | null;
    panelRef.current = scrollEl;
    listRef.current = contentEl;
    if (!scrollEl) return;

    scrollEl.setAttribute("data-room-timeline", "");
    scrollEl.setAttribute("role", "region");
    scrollEl.setAttribute("aria-label", ariaLabel);
    scrollEl.tabIndex = 0;

    const handleScroll = () => onScroll();
    const handleClickCapture = (event: MouseEvent) => {
      const target = event.target as Element | null;
      if (target?.closest("button[aria-expanded],summary")) {
        onRemember();
      }
    };

    scrollEl.addEventListener("scroll", handleScroll, { passive: true });
    scrollEl.addEventListener("click", handleClickCapture, true);
    return () => {
      scrollEl.removeEventListener("scroll", handleScroll);
      scrollEl.removeEventListener("click", handleClickCapture, true);
      scrollEl.removeAttribute("data-room-timeline");
      scrollEl.removeAttribute("role");
      scrollEl.removeAttribute("aria-label");
      if (panelRef.current === scrollEl) panelRef.current = null;
      if (listRef.current === contentEl) listRef.current = null;
    };
  }, [scrollRef, contentRef, panelRef, listRef, ariaLabel, onScroll, onRemember]);

  return null;
}
