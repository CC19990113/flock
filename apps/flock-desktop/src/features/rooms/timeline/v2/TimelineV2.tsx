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
import {
  ChevronsUpDown,
  Loader2,
  MessageSquareText,
  Sparkles,
  Workflow,
  X,
} from "lucide-react";
import { Button } from "@heroui/react";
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
import { api } from "@/api";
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
import { MAIN_CHANNEL_ID, messageChannelId } from "../../channels/model";
import { useRoomItems, type RoomStore } from "../../stream/view";
import { groupDeliveries } from "../view/DeliveryGroup";
import { useReadingPosition } from "../view/reading";
import { openSession } from "../view/session";
import { buildRoomFlowGraph, type FlowNode } from "./flowGraph";
import { getTimelineV2Labels } from "./labels";
import { MessageV2, type MessageExpandSignal, type MessageV2Props } from "./MessageV2";
import { RoomFlowBoard } from "./RoomFlowBoard";
import { SearchOverlay } from "./SearchOverlay";
import { resolveStrictSender } from "./sender";

type ReadStatus = Pick<Resource<unknown>, "status" | "refreshing" | "error" | "retry">;

export interface TimelineV2Props {
  store: RoomStore;
  room: Room;
  rooms?: Room[];
  messages: ChatMessage[];
  channelId?: string;
  channelMessageCount?: number;
  onHistoryExpanded?: (messages: ChatMessage[]) => void;
  onLocatedMessage?: (message: ChatMessage) => void;
  onRevealMessageChannel?: (message: ChatMessage) => void;
  onJumpToMessage?: (messageId: string) => void;
  messageRead?: ReadStatus;
  pagedHistory?: boolean;
  roomHistory?: {
    hasOlder: boolean;
    expanded: boolean;
    legacyLimit?: 100 | 500;
    loadingOlder: boolean;
    olderError?: Error;
    loadOlder: () => Promise<void>;
  };
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  peerAvatars?: Record<string, string>;
  approvals?: readonly RoomApproval[];
  onResolveApproval?: ResolveApprovalHandler;
  actions: MessageV2Props["actions"];
  onStopRequest?: MessageV2Props["onStopRequest"];
  onSupplement?: MessageV2Props["onSupplement"];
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
  /** Initial view mode for the room (defaults to `"board"` unless deep-linked to a message). */
  defaultViewMode?: "board" | "chat";
  className?: string;
}

export function TimelineV2({
  store,
  room,
  rooms,
  messages,
  channelId,
  channelMessageCount = 0,
  onHistoryExpanded,
  onLocatedMessage,
  onRevealMessageChannel,
  onJumpToMessage,
  messageRead,
  roomHistory,
  pagedHistory,
  deliveries,
  peers,
  sessions,
  peerAvatars,
  approvals = [],
  onResolveApproval,
  actions,
  onStopRequest,
  onSupplement,
  hit = null,
  onHit,
  onClearHit,
  onReply,
  searchOpen,
  onSearchOpenChange,
  hideSearchOverlay = false,
  composer,
  defaultViewMode = "board",
  className,
}: TimelineV2Props) {
  const roomId = room.id;
  const { route, online, sleeping, navigate } = useDesktop();
  const { t, resolvedLocale } = usePreferences();
  const labels = getTimelineV2Labels(resolvedLocale);
  const canInteract = online && !sleeping;

  const [extra, setExtra] = useState<ChatMessage[] | null>(null);
  const expanded = !!roomHistory?.expanded || extra !== null;
  const prependAnchor = useRef<{ row: HTMLElement; top: number } | null>(null);
  const [failedRead, setFailedRead] = useState<{
    roomId: string;
    channelId?: string;
    error: Error;
  } | null>(null);
  const [localHighlight, setLocalHighlight] = useState<string | null>(null);
  const highlightTimer = useRef<ReturnType<typeof setTimeout> | undefined>(
    undefined,
  );
  const [newMessageCount, setNewMessageCount] = useState(0);

  const rootRef = useRef<HTMLDivElement | null>(null);
  const [expandSignal, setExpandSignal] = useState<MessageExpandSignal | null>(
    null,
  );
  const allExpanded = expandSignal?.expanded ?? false;
  const scroll = useReadingPosition(channelId && channelId !== MAIN_CHANNEL_ID ? JSON.stringify([roomId, channelId]) : roomId, expanded);
  const { restore, jump } = scroll;
  const stopStickRef = useRef<(() => void) | null>(null);

  const routeTarget =
    route.tab === "rooms" && (!route.roomId || route.roomId === roomId)
      ? route.messageId
      : undefined;
  const [viewMode, setViewMode] = useState<"board" | "chat">(
    routeTarget ? "chat" : defaultViewMode,
  );
  const pendingJumpRef = useRef<string | null>(null);
  const match =
    hit?.message.room_id === roomId && hit.message.id === routeTarget
      ? hit
      : null;
  const history = useMemo(
    () => (extra ? [...extra, ...messages] : messages),
    [extra, messages],
  );
  const roomItems = useRoomItems(store, roomId, history);

  const messagesById = useMemo(() => {
    const byId = new Map<string, ChatMessage>();
    for (const item of roomItems) {
      if (item.kind === "message" && item.message.room_id === roomId) {
        byId.set(item.message.id, item.message);
      }
    }
    return byId;
  }, [roomItems, roomId]);

  // New Hub frames carry their own channel even when the request is on an
  // older page. Legacy frames need the request before they can be placed.
  const items = useMemo(() => channelId === undefined ? roomItems : roomItems.filter(item => {
    if (item.kind === "stream" && item.stream.channel_id) return item.stream.channel_id === channelId;
    const message = item.kind === "message" ? item.message : messagesById.get(item.stream.message_id ?? "");
    return !!message && messageChannelId(message) === channelId;
  }), [roomItems, messagesById, channelId]);

  const targetMessage = routeTarget ? messagesById.get(routeTarget) ?? match?.message : undefined;
  const revealedRoute = useRef<{ route: RouteTarget; channel: string } | null>(null);
  useLayoutEffect(() => {
    if (!targetMessage || !onRevealMessageChannel) return;
    const channel = messageChannelId(targetMessage);
    if (revealedRoute.current?.route === route && revealedRoute.current.channel === channel) return;
    revealedRoute.current = { route, channel };
    if (channel !== channelId) onRevealMessageChannel(targetMessage);
  }, [route, targetMessage, channelId, onRevealMessageChannel]);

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
  const roomDeliveries = useMemo(
    () => deliveries.filter((d) => d.room_id === roomId),
    [deliveries, roomId],
  );
  const flowGraph = useMemo(
    () =>
      buildRoomFlowGraph(items, roomDeliveries, peers, labels, t.rooms.humanSender),
    [items, roomDeliveries, peers, labels, t.rooms.humanSender],
  );

  // Count appends only. Loading an older page does not create unread messages.
  const previousTail = useRef(items.at(-1)?.key);
  useLayoutEffect(() => {
    setNewMessageCount(0);
    previousTail.current = undefined;
    prependAnchor.current = null;
    pendingJumpRef.current = null;
    setLocalHighlight(null);
  }, [roomId, channelId]);
  useEffect(() => {
    const tail = previousTail.current;
    previousTail.current = items.at(-1)?.key;
    if (!scroll.reading) setNewMessageCount(0);
    else if (tail && tail !== previousTail.current) {
      const index = items.findIndex(item => item.key === tail);
      if (index >= 0) setNewMessageCount(count => count + items.length - index - 1);
    }
  }, [items, scroll.reading]);

  const selectedKey = routeTarget && itemKeyByMessageId.get(routeTarget);
  const selected = !!selectedKey;
  const loading = messageRead?.status === "loading";
  const savedKey = scroll.saved?.row?.id;
  const incompleteChannel = channelId !== undefined && channelId !== MAIN_CHANNEL_ID &&
    itemKeyByMessageId.size < channelMessageCount;
  const failure = failedRead?.roomId === roomId && failedRead.channelId === channelId
    ? failedRead.error : null;
  const missingTarget = !!routeTarget && !messagesById.has(routeTarget);
  const restoreOlder = !!scroll.saved?.expanded && !!savedKey && !items.some(item => item.key === savedKey);
  // Controllers with a paged history read by channel. Older hosts still have one room-wide window.
  const legacy = !pagedHistory && !roomHistory;
  const [lookup, setLookup] = useState<{ id: string; error?: Error }>();
  const resolvedLookup = lookup?.id === routeTarget ? lookup : undefined;
  const needLookup = !!pagedHistory && missingTarget && !resolvedLookup;
  useEffect(() => {
    if (!needLookup || !routeTarget || !canInteract) return;
    const controller = new AbortController();
    void api.listRoomMessages(roomId, 1, { message_id: routeTarget, signal: controller.signal }).then(rows => {
      if (controller.signal.aborted) return;
      if (rows.length !== 1 || rows[0].id !== routeTarget || rows[0].room_id !== roomId) {
        throw new Error(labels.unsupportedLookup);
      }
      if (onLocatedMessage) {
        onLocatedMessage(rows[0]);
      } else {
        const updated = [...(extra ?? []), rows[0]];
        setExtra(updated);
        onHistoryExpanded?.(updated);
      }
      setLookup({ id: routeTarget });
    }).catch(cause => {
      if (!controller.signal.aborted) setLookup({
        id: routeTarget, error: cause instanceof Error ? cause : new Error(String(cause)),
      });
    });
    return () => controller.abort();
  }, [roomId, channelId, routeTarget, needLookup, canInteract, labels.unsupportedLookup, extra, onHistoryExpanded, onLocatedMessage]);
  useEffect(() => { if (!routeTarget) setLookup(undefined); }, [routeTarget]);
  const needHistory = !loading && (legacy
    ? !expanded && (incompleteChannel || missingTarget || restoreOlder)
    : needLookup || (!!roomHistory?.hasOlder && !routeTarget && restoreOlder));
  const channelOutsideHistory = incompleteChannel && items.length === 0 && !needHistory;
  const readError = messageRead?.status === "error" ? messageRead.error : null;
  const error = (missingTarget && resolvedLookup?.error) || roomHistory?.olderError || (needHistory && failure) || readError;
  const standalone = !selected && !loading && !needHistory && !error && match &&
    (channelId === undefined || messageChannelId(match.message) === channelId) ? match : null;

  useEffect(() => {
    if (!legacy || !needHistory || failure || !canInteract) return;
    const controller = new AbortController();
    void api
      .listRoomMessages(roomId, 500, { signal: controller.signal })
      .then((rows) => {
        if (controller.signal.aborted) return;
        store.reconcile(roomId, rows);
        setExtra(rows);
        onHistoryExpanded?.(rows);
      })
      .catch((cause) => {
        if (controller.signal.aborted) return;
        setFailedRead({
          roomId, channelId,
          error: cause instanceof Error ? cause : new Error(String(cause)),
        });
      });
    return () => controller.abort();
  }, [legacy, roomId, channelId, store, needHistory, failure, canInteract, onHistoryExpanded]);

  useEffect(() => {
    if (needHistory && !needLookup && !error && canInteract && roomHistory && !roomHistory.loadingOlder) {
      void roomHistory.loadOlder();
    }
  }, [needHistory, needLookup, error, canInteract, roomHistory]);

  function prepend() {
    if (!canInteract || !roomHistory?.hasOlder || roomHistory.loadingOlder) return;
    stopStickRef.current?.();
    const row = scroll.list.current?.querySelector<HTMLElement>("[data-row-key]");
    if (row) prependAnchor.current = { row, top: row.getBoundingClientRect().top };
    void roomHistory.loadOlder();
  }

  const locatedRef = useRef<RouteTarget | null>(null);
  useLayoutEffect(() => {
    if (viewMode !== "chat" || !scroll.panel.current || !scroll.list.current) return;
    if (prependAnchor.current && !roomHistory?.loadingOlder) {
      const { row, top } = prependAnchor.current;
      prependAnchor.current = null;
      if (row.isConnected && scroll.panel.current) {
        scroll.panel.current.scrollTop += row.getBoundingClientRect().top - top;
        scroll.remember();
      }
    } else if (selectedKey && locatedRef.current !== route) {
      locatedRef.current = route;
      stopStickRef.current?.();
      jump(selectedKey, Boolean(expanded));
    } else if (scroll.reading) {
      stopStickRef.current?.();
      restore();
    }
  }, [viewMode, route, selectedKey, expanded, jump, restore, items, scroll.reading, scroll.panel, scroll.list, roomHistory?.loadingOlder]);

  useEffect(() => {
    if (routeTarget) {
      setViewMode("chat");
    }
  }, [route, routeTarget]);

  useEffect(() => {
    if (viewMode === "board") {
      rootRef.current?.style.setProperty("--timeline-scrollbar-w", "0px");
    }
  }, [viewMode]);

  useEffect(() => {
    if (viewMode !== "chat" || !pendingJumpRef.current) return;
    const targetKey = pendingJumpRef.current;
    pendingJumpRef.current = null;
    stopStickRef.current?.();
    let raf1 = 0;
    let raf2 = 0;
    raf1 = window.requestAnimationFrame(() => {
      raf2 = window.requestAnimationFrame(() => {
        const root = rootRef.current;
        if (!root) return;
        const selector =
          typeof CSS !== "undefined" && typeof CSS.escape === "function"
            ? `[data-row-key="${CSS.escape(targetKey)}"]`
            : `[data-row-key="${targetKey.replace(/"/g, '\\"')}"]`;
        const el = root.querySelector(selector);
        if (el instanceof HTMLElement) {
          el.scrollIntoView({ block: "center", behavior: "instant" as ScrollBehavior });
        }
        stopStickRef.current?.();
      });
    });
    return () => {
      window.cancelAnimationFrame(raf1);
      window.cancelAnimationFrame(raf2);
    };
  }, [viewMode, items]);

  useEffect(() => () => clearTimeout(highlightTimer.current), []);

  const handleSelectFlowNode = useCallback((node: FlowNode) => {
    pendingJumpRef.current = node.jumpKey;
    setLocalHighlight(node.jumpKey);
    clearTimeout(highlightTimer.current);
    highlightTimer.current = setTimeout(() => setLocalHighlight(null), 3000);
    setViewMode("chat");
  }, []);

  const handleSwitchMode = useCallback((next: "board" | "chat") => {
    if (next === "chat") {
      pendingJumpRef.current = null;
      setLocalHighlight(null);
    }
    setViewMode(next);
  }, []);

  const handleJumpToMessage = useCallback(
    (messageId: string) => {
      const key = itemKeyByMessageId.get(messageId);
      if (!key) {
        onJumpToMessage?.(messageId);
        return;
      }
      stopStickRef.current?.();
      jump(key, Boolean(expanded));
      setLocalHighlight(key);
      clearTimeout(highlightTimer.current);
      highlightTimer.current = setTimeout(() => setLocalHighlight(null), 2200);
    },
    [itemKeyByMessageId, jump, expanded, onJumpToMessage],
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

  function visibleSource(reference?: string | null) {
    const id = reference?.trim();
    return id && itemKeyByMessageId.has(id) ? messagesById.get(id) : undefined;
  }
  const allRooms = rooms ?? [room];

  const hasNonHumanItems = useMemo(
    () =>
      items.some((item) => {
        if (item.kind === "stream") return true;
        return !resolveStrictSender(
          item.message.from_peer,
          peers,
          labels,
          t.rooms.humanSender,
        ).isHuman;
      }),
    [items, peers, labels, t.rooms.humanSender],
  );

  const handleToggleExpandAll = useCallback(() => {
    setExpandSignal((prev) => ({
      expanded: !(prev?.expanded ?? false),
      seq: (prev?.seq ?? 0) + 1,
    }));
  }, []);

  const hasRoomApprovals = useMemo(
    () => approvals.some((a) => a.room_id === roomId),
    [approvals, roomId],
  );

  const showEmptyState = !routeTarget && !loading && !error && !needHistory && !channelOutsideHistory;
  const hasBanner = Boolean(
    routeTarget || error || needHistory || channelOutsideHistory ||
    (loading && (items.length === 0 || incompleteChannel)),
  );
  function historyStatus() {
    if (loading || needHistory) return canInteract ? labels.loading : labels.offline;
    if (routeTarget && !selected) return legacy ? labels.legacyMissing : labels.missing;
    if (channelOutsideHistory) return labels.channelOutsideHistory;
    return selected ? labels.located : labels.refreshing;
  }

  const viewSwitcher = (
    <div
      role="group"
      aria-label={labels.viewSwitchAria}
      data-timeline-view-switch=""
      className="inline-flex h-7 shrink-0 items-center rounded-full border border-border/60 bg-card p-0.5 shadow-[var(--surface-shadow)]"
    >
      <button
        type="button"
        data-view-mode="board"
        aria-pressed={viewMode === "board"}
        onClick={() => handleSwitchMode("board")}
        className={cn(
          "inline-flex h-6 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors",
          viewMode === "board"
            ? "bg-primary/12 text-primary shadow-none"
            : "text-muted-foreground hover:text-foreground",
        )}
      >
        <Workflow className="h-3 w-3 shrink-0" aria-hidden="true" />
        <span>{labels.viewBoard}</span>
      </button>
      <button
        type="button"
        data-view-mode="chat"
        aria-pressed={viewMode === "chat"}
        onClick={() => handleSwitchMode("chat")}
        className={cn(
          "inline-flex h-6 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-colors",
          viewMode === "chat"
            ? "bg-primary/12 text-primary shadow-none"
            : "text-muted-foreground hover:text-foreground",
        )}
      >
        <MessageSquareText className="h-3 w-3 shrink-0" aria-hidden="true" />
        <span>{labels.viewChat}</span>
      </button>
    </div>
  );

  return (
    <div
      ref={rootRef}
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
              channelId={channelId}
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

      {roomHistory?.legacyLimit && (
        <div data-history-limit={roomHistory.legacyLimit} className="px-4 py-1 text-center text-xs text-muted-foreground">
          {labels.historyRange.replace("{limit}", String(roomHistory.legacyLimit))}
        </div>
      )}

      {/* Main pane: default Flow Board OR full Chat Conversation */}
      <div className="relative flex min-h-0 flex-1 flex-col">
        {hasBanner && (
          <div className="pointer-events-none absolute inset-x-0 top-2 z-30 flex justify-center px-4">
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
                      if (resolvedLookup?.error) setLookup(undefined);
                      else if (failure) setFailedRead(null);
                      else if (roomHistory?.olderError) void roomHistory.loadOlder();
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
                  <span className="truncate">{historyStatus()}</span>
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

        {viewMode === "board" ? (
          <RoomFlowBoard
            graph={flowGraph}
            messagesById={messagesById}
            peerAvatars={peerAvatars}
            locale={resolvedLocale}
            labels={labels}
            t={t}
            viewSwitcher={viewSwitcher}
            showEmptyState={showEmptyState}
            onSelectNode={handleSelectFlowNode}
            approvalsNode={
              hasRoomApprovals ? (
                <div className="mx-auto w-full max-w-[800px]">
                  <RoomApprovalList
                    roomId={roomId}
                    approvals={approvals}
                    peers={peers}
                    peerAvatars={peerAvatars}
                    disabled={!canInteract}
                    onResolveApproval={onResolveApproval}
                    onOpenInApp={handleOpenApprovalApp}
                  />
                </div>
              ) : undefined
            }
          />
        ) : (
          <>
            <Conversation
              initial="instant"
              resize="instant"
              className="min-h-0 flex-1"
            >
              <ConversationContent
                scrollClassName="px-4"
                className="max-w-[800px] gap-3.5 px-0 pb-12 pt-11"
              >
                {roomHistory?.hasOlder && (
                  <button type="button" className="mx-auto text-xs text-primary hover:underline"
                    disabled={!canInteract || roomHistory.loadingOlder} onClick={prepend}>
                    {roomHistory.loadingOlder ? labels.loading : labels.older}
                  </button>
                )}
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
                  const replyTarget = item.kind === "message" ? visibleSource(item.message.reply_to) : undefined;
                  const sourceTarget = item.kind === "message" ? visibleSource(item.message.source_message_id) : undefined;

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
                        expandSignal={expandSignal}
                        replyTarget={replyTarget}
                        sourceTarget={sourceTarget}
                        deliveries={
                          item.kind === "message"
                            ? groups.get(item.message.id)
                            : undefined
                        }
                        actions={actions}
                        onSupplement={canInteract ? onSupplement : undefined}
                        onStopRequest={canInteract ? onStopRequest : undefined}
                        onReply={canInteract ? onReply : undefined}
                        onJumpToMessage={onJumpToMessage || replyTarget || sourceTarget ? handleJumpToMessage : undefined}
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
                  showEmptyState && (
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
              <ConversationReadingBridge
                rootRef={rootRef}
                panelRef={scroll.panel}
                listRef={scroll.list}
                ariaLabel={labels.messages}
                reading={scroll.reading}
                itemCount={items.length}
                onScroll={() => {
                  scroll.onScroll();
                  const panel = scroll.panel.current;
                  if (panel && panel.scrollTop <= 1 && panel.scrollHeight > panel.clientHeight &&
                      !error && !loading && !needHistory) prepend();
                }}
                onRemember={scroll.remember}
                stopStickRef={stopStickRef}
              />
            </Conversation>

            {/* Floating top-left [面板 | 对话] switcher */}
            <div
              className={cn(
                "pointer-events-none absolute left-4 z-20 flex justify-start",
                hasBanner ? "top-12" : "top-2.5",
              )}
            >
              <div className="pointer-events-auto">{viewSwitcher}</div>
            </div>

            {hasNonHumanItems && (
              <div
                data-expand-all-floating=""
                className={cn(
                  "pointer-events-none absolute right-0 z-20 flex justify-end",
                  hasBanner ? "top-12" : "top-2.5",
                )}
                style={{
                  paddingRight: "calc(1rem + var(--timeline-scrollbar-w, 0px))",
                }}
              >
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  data-expand-all-toggle=""
                  onPress={handleToggleExpandAll}
                  className="pointer-events-auto h-7 gap-1.5 rounded-full border border-border/60 bg-card px-3 text-[11px] font-medium text-muted-foreground shadow-[var(--surface-shadow)] hover:bg-secondary hover:text-foreground"
                >
                  <ChevronsUpDown className="h-3 w-3" aria-hidden="true" />
                  <span>{allExpanded ? labels.collapseAll : labels.expandAll}</span>
                </Button>
              </div>
            )}
          </>
        )}
      </div>

      {/* Composer dock strictly aligned to max-w-[800px] compensating for viewport scrollbar width */}
      {composer && (
        <div
          className="w-full shrink-0 pl-4 pb-4 pt-1.5"
          style={{ paddingRight: "calc(1rem + var(--timeline-scrollbar-w, 0px))" }}
        >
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
              defaultExpanded
              replyTarget={visibleSource(standalone.message.reply_to)}
              sourceTarget={visibleSource(standalone.message.source_message_id)}
              onJumpToMessage={onJumpToMessage}
              deliveries={groups.get(standalone.message.id)}
              actions={actions}
              onSupplement={canInteract && onSupplement ? message => {
                onClearHit?.();
                onSupplement(message);
              } : undefined}
              onStopRequest={canInteract && onStopRequest ? action => {
                onClearHit?.();
                onStopRequest(action);
              } : undefined}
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
  rootRef,
  panelRef,
  listRef,
  ariaLabel,
  reading,
  itemCount,
  onScroll,
  onRemember,
  stopStickRef,
}: {
  rootRef: MutableRefObject<HTMLDivElement | null>;
  panelRef: MutableRefObject<HTMLDivElement | null>;
  listRef: MutableRefObject<HTMLDivElement | null>;
  ariaLabel: string;
  reading: boolean;
  itemCount: number;
  onScroll: () => void;
  onRemember: () => void;
  stopStickRef: MutableRefObject<(() => void) | null>;
}) {
  const { scrollRef, contentRef, stopScroll } = useStickToBottomContext();

  const measureScrollbar = useCallback(() => {
    const scrollEl = scrollRef.current as HTMLDivElement | null;
    const rootEl = rootRef.current;
    if (!scrollEl || !rootEl) return;
    const scrollbarW = Math.max(0, scrollEl.offsetWidth - scrollEl.clientWidth);
    rootEl.style.setProperty("--timeline-scrollbar-w", `${scrollbarW}px`);
  }, [scrollRef, rootRef]);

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
    measureScrollbar();
  }, [measureScrollbar, itemCount]);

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

    measureScrollbar();

    let resizeObserver: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      resizeObserver = new ResizeObserver(() => {
        measureScrollbar();
      });
      resizeObserver.observe(scrollEl);
      if (contentEl) {
        resizeObserver.observe(contentEl);
      }
    }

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
      resizeObserver?.disconnect();
      scrollEl.removeEventListener("scroll", handleScroll);
      scrollEl.removeEventListener("click", handleClickCapture, true);
      scrollEl.removeAttribute("data-room-timeline");
      scrollEl.removeAttribute("role");
      scrollEl.removeAttribute("aria-label");
      rootRef.current?.style.removeProperty("--timeline-scrollbar-w");
      if (panelRef.current === scrollEl) panelRef.current = null;
      if (listRef.current === contentEl) listRef.current = null;
    };
  }, [
    scrollRef,
    contentRef,
    panelRef,
    listRef,
    rootRef,
    ariaLabel,
    onScroll,
    onRemember,
    measureScrollbar,
  ]);

  return null;
}
