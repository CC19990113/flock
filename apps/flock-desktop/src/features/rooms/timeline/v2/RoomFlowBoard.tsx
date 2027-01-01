import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  ArrowRight,
  CircleAlert,
  CircleCheck,
  CircleHelp,
  CirclePlay,
  CircleStop,
  CircleX,
  Clock,
  CornerUpRight,
  Database,
  Flag,
  Maximize,
  Minus,
  Plus,
  Send,
  Sparkles,
  Terminal,
  User,
} from "lucide-react";
import { formatTimestamp } from "@/api";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import { fmt } from "@/i18n";
import { cn } from "@/lib/utils";
import type { Messages } from "@/i18n";
import {
  FLOW_NODE_HEIGHT,
  FLOW_NODE_WIDTH,
  type FlowEdge,
  type FlowNode,
  type FlowNodeStatus,
  type RoomFlowGraph,
} from "./flowGraph";
import type { TimelineV2Labels } from "./labels";
import type { ChatMessage } from "@/types";
import { requestStage, rootRequestStage } from "./roomCoord";
import { resolveAvatarUrl } from "./sender";
import { formatCompactTokens } from "./tokenUsage";

export interface RoomFlowBoardProps {
  graph: RoomFlowGraph;
  messagesById?: ReadonlyMap<string, ChatMessage>;
  peerAvatars?: Record<string, string>;
  locale: string;
  labels: TimelineV2Labels;
  t: Messages;
  viewSwitcher: ReactNode;
  showEmptyState?: boolean;
  approvalsNode?: ReactNode;
  onSelectNode: (node: FlowNode) => void;
  className?: string;
}

const CANVAS_GRID = "bg-background bg-[radial-gradient(color-mix(in_oklab,var(--border-strong)_62%,transparent)_0.8px,transparent_1px)] bg-[length:20px_20px]";

const AVATAR_TONES = [
  "bg-sky-500/12",
  "bg-violet-500/12",
  "bg-teal-500/12",
  "bg-amber-500/12",
  "bg-rose-500/12",
];

function avatarTone(id: string): string {
  let hash = 0;
  for (const char of id) hash = (Math.imul(hash, 31) + char.codePointAt(0)!) >>> 0;
  return AVATAR_TONES[hash % AVATAR_TONES.length];
}

const STATUS_ORDER: readonly FlowNodeStatus[] = [
  "running",
  "pending_answer",
  "pending_summary",
  "partial_success",
  "request_unconfirmed",
  "delivered",
  "received",
  "delivering",
  "failed",
  "unconfirmed",
  "stopped",
  "already_failed",
  "already_received",
  "cancelled",
  "completed",
  "sent",
];

const STATUS_ICON = {
  running: CirclePlay,
  pending_answer: Clock,
  pending_summary: Clock,
  partial_success: CircleAlert,
  request_unconfirmed: CircleHelp,
  delivered: CircleCheck,
  received: Send,
  delivering: Clock,
  failed: CircleAlert,
  unconfirmed: CircleHelp,
  stopped: CircleStop,
  already_failed: CircleAlert,
  already_received: Send,
  cancelled: CircleX,
  completed: CircleCheck,
  sent: Send,
} satisfies Record<FlowNodeStatus, typeof CircleCheck>;

const STATUS_BORDER: Record<FlowNodeStatus, string> = {
  running: "border-primary/50",
  pending_answer: "border-amber-500/45",
  pending_summary: "border-amber-500/45",
  partial_success: "border-amber-500/45",
  request_unconfirmed: "border-amber-500/45",
  delivered: "border-emerald-500/40",
  received: "border-border/80",
  delivering: "border-amber-500/45",
  failed: "border-destructive/55",
  unconfirmed: "border-amber-500/45",
  stopped: "border-border/80",
  already_failed: "border-destructive/55",
  already_received: "border-border/80",
  cancelled: "border-border/80",
  completed: "border-emerald-500/40",
  sent: "border-border/80",
};

const STATUS_ICON_CLASS: Record<FlowNodeStatus, string> = {
  running: "text-primary",
  pending_answer: "text-amber-700 dark:text-amber-400",
  pending_summary: "text-amber-700 dark:text-amber-400",
  partial_success: "text-amber-700 dark:text-amber-400",
  request_unconfirmed: "text-amber-700 dark:text-amber-400",
  delivered: "text-emerald-700 dark:text-emerald-400",
  received: "text-muted-foreground",
  delivering: "text-amber-700 dark:text-amber-400",
  failed: "text-destructive",
  unconfirmed: "text-amber-700 dark:text-amber-400",
  stopped: "text-muted-foreground",
  already_failed: "text-destructive",
  already_received: "text-muted-foreground",
  cancelled: "text-muted-foreground",
  completed: "text-emerald-700 dark:text-emerald-400",
  sent: "text-primary",
};

export function RoomFlowBoard({
  graph,
  messagesById,
  peerAvatars,
  locale,
  labels,
  viewSwitcher,
  showEmptyState = true,
  approvalsNode,
  onSelectNode,
  className,
}: RoomFlowBoardProps) {
  const markerPrefix = useId().replace(/[^A-Za-z0-9_-]/g, "");
  const arrowDefault = `${markerPrefix}-arrow-default`;
  const arrowPrimary = `${markerPrefix}-arrow-primary`;
  const arrowViolet = `${markerPrefix}-arrow-violet`;
  const arrowDanger = `${markerPrefix}-arrow-danger`;

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const buttonRefs = useRef(new Map<string, HTMLButtonElement>());
  const dragRef = useRef<{
    id: number;
    startX: number;
    startY: number;
    scrollLeft: number;
    scrollTop: number;
  } | null>(null);
  const initializedRef = useRef(false);
  const cycleCursorRef = useRef<Record<string, number>>({});

  const [hoverId, setHoverId] = useState<string | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [zoom, setZoom] = useState<number | "fit" | "auto">("auto");
  const [fit, setFit] = useState<number | null>(null);

  const { nodes, order, edges, width, height, counts } = graph;
  const activeId = hoverId ?? focusId;
  const activeIndex = activeId === null ? -1 : nodes.findIndex(({ id }) => id === activeId);
  const scale =
    zoom === "auto"
      ? Math.max(0.7, fit ?? 1)
      : zoom === "fit"
        ? (fit ?? 1)
        : zoom;
  const scaleRef = useRef(scale);
  scaleRef.current = scale;
  const pendingAnchorRef = useRef<{
    contentX: number;
    contentY: number;
    cursorX: number;
    cursorY: number;
  } | null>(null);

  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (!el || nodes.length === 0 || width === 0 || height === 0) return;
    const measure = () => {
      if (el.offsetWidth <= 2 || el.offsetHeight <= 2) return;
      const nextFit = Math.min(
        1,
        (el.offsetWidth - 24) / width,
        (el.offsetHeight - 24) / height,
      );
      setFit(Math.max(0.35, nextFit));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [nodes.length, width, height]);

  // Open at the first visible sender. On a tall graph, keep its card in view.
  useLayoutEffect(() => {
    const el = viewportRef.current;
    const first = nodes[0];
    if (!el?.clientHeight || !first || fit === null || initializedRef.current) return;
    initializedRef.current = true;
    el.scrollTop = Math.max(0, (first.y + FLOW_NODE_HEIGHT / 2) * scale - el.clientHeight / 2);
  }, [fit, nodes, scale]);

  // Cursor-anchored mouse wheel zoom scoped strictly to the Flow Board canvas
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || nodes.length === 0) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      const rawDy =
        event.deltaMode === 1
          ? event.deltaY * 16
          : event.deltaMode === 2
            ? event.deltaY * 100
            : event.deltaY;
      const dy = Math.max(-120, Math.min(120, rawDy));
      if (dy === 0) return;
      const prevScale = scaleRef.current;
      const nextScale = Math.min(
        2,
        Math.max(0.35, Math.round(prevScale * Math.exp(-dy * 0.0022) * 1000) / 1000),
      );
      if (nextScale === prevScale) return;
      const rect = el.getBoundingClientRect();
      const cursorX = event.clientX - rect.left;
      const cursorY = event.clientY - rect.top;
      pendingAnchorRef.current = {
        contentX: (el.scrollLeft + cursorX) / prevScale,
        contentY: (el.scrollTop + cursorY) / prevScale,
        cursorX,
        cursorY,
      };
      setZoom(nextScale);
    };
    el.addEventListener("wheel", handleWheel, { passive: false });
    return () => el.removeEventListener("wheel", handleWheel);
  }, [nodes.length]);

  useLayoutEffect(() => {
    const anchor = pendingAnchorRef.current;
    const el = viewportRef.current;
    if (!anchor || !el) return;
    pendingAnchorRef.current = null;
    el.scrollLeft = Math.max(0, anchor.contentX * scale - anchor.cursorX);
    el.scrollTop = Math.max(0, anchor.contentY * scale - anchor.cursorY);
  }, [scale]);

  const directNeighbors = useMemo(() => {
    if (activeIndex < 0) return null;
    return {
      parents: new Set(nodes[activeIndex].parents),
      children: new Set(nodes[activeIndex].children),
    };
  }, [nodes, activeIndex]);

  function statusLabel(status: FlowNodeStatus): string {
    switch (status) {
      case "pending_answer":
      case "pending_summary":
      case "partial_success":
      case "delivered":
        return labels.direction.stage[status];
      case "request_unconfirmed":
        return labels.direction.stage.unconfirmed;
      case "received":
        return locale === "zh-CN" ? "已接收" : "Received";
      case "running":
        return labels.statusRunning;
      case "delivering":
        return labels.statusDelivering;
      case "failed":
        return labels.statusFailed;
      case "completed":
        return labels.statusCompleted;
      case "sent":
        return labels.board.statusSent;
      case "cancelled":
        return labels.control.status.cancelled;
      default:
        return labels.control.stopStatus[status];
    }
  }

  function edgeStyle(edge: FlowEdge) {
    if (activeIndex >= 0) {
      if (edge.from === activeIndex) {
        return { stroke: "#8b5cf6", marker: arrowViolet, opacity: 1, width: 2.3 };
      }
      if (edge.to === activeIndex) {
        return { stroke: "var(--primary)", marker: arrowPrimary, opacity: 1, width: 2.3 };
      }
      return { stroke: "var(--foreground)", marker: arrowDefault, opacity: 0.42, width: 1.7 };
    }
    if (edge.failed) {
      return { stroke: "var(--destructive)", marker: arrowDanger, opacity: 0.9, width: 1.8 };
    }
    if (edge.active) {
      return { stroke: "var(--primary)", marker: arrowPrimary, opacity: 0.9, width: 1.8 };
    }
    return {
      stroke: "var(--foreground)",
      marker: arrowDefault,
      opacity: edge.inferred ? 0.68 : 0.82,
      width: edge.inferred ? 1.9 : 2.1,
    };
  }

  function nodeRelation(idx: number): "active" | "neighbor" | "dim" | "none" {
    if (!directNeighbors || activeIndex < 0) return "none";
    if (idx === activeIndex) return "active";
    if (directNeighbors.parents.has(idx) || directNeighbors.children.has(idx)) {
      return "neighbor";
    }
    return "dim";
  }

  function cycleStatusNode(status: FlowNodeStatus) {
    const matches = order.filter((i) => nodes[i].status === status);
    if (matches.length === 0) return;
    const prev = cycleCursorRef.current[status] ?? -1;
    const nextPos = (prev + 1) % matches.length;
    cycleCursorRef.current[status] = nextPos;
    const target = nodes[matches[nextPos]];
    const btn = buttonRefs.current.get(target.id);
    if (btn) {
      btn.focus({ preventScroll: true });
      btn.scrollIntoView({ block: "center", inline: "center", behavior: "smooth" });
    }
  }

  const visibleStatuses = STATUS_ORDER.filter((s) => counts[s] > 0);
  const hasInferred = edges.some((edge) => edge.inferred);

  return (
    <div
      data-room-flow-board=""
      className={cn("relative flex min-h-0 flex-1 flex-col", className)}
    >
      {/* Top toolbar: pinned left [面板 | 对话] switcher, node count, status pills, zoom controls */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border/50 bg-card px-4 py-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {viewSwitcher}
          {nodes.length > 0 && (
            <span className="whitespace-nowrap text-[11px] font-medium tabular-nums text-muted-foreground">
              {fmt(labels.board.nodeCount, { count: nodes.length })}
            </span>
          )}
          {visibleStatuses.length > 0 && (
            <div className="flex flex-wrap items-center gap-1">
              {visibleStatuses.map((status) => {
                const Icon = STATUS_ICON[status];
                return (
                  <button
                    key={status}
                    type="button"
                    data-flow-status-pill={status}
                    onClick={() => cycleStatusNode(status)}
                    className="inline-flex h-6 cursor-pointer items-center gap-1 whitespace-nowrap rounded-full bg-secondary/75 px-2.5 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/40"
                  >
                    <Icon
                      className={cn("h-3 w-3 shrink-0", STATUS_ICON_CLASS[status])}
                      aria-hidden="true"
                    />
                    <span>{statusLabel(status)}</span>
                    <strong className="tabular-nums text-foreground">
                      {counts[status]}
                    </strong>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <div className="ml-auto flex shrink-0 items-center gap-0.5">
          <button
            type="button"
            aria-label={labels.board.zoomOut}
            title={labels.board.zoomOut}
            disabled={nodes.length === 0 || scale <= 0.35}
            onClick={() => setZoom(Math.max(0.35, Math.round((scale - 0.15) * 100) / 100))}
            className="inline-flex h-6.5 w-6.5 cursor-pointer items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Minus className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
          <button
            type="button"
            data-zoom-percent={Math.round(scale * 100)}
            aria-label={labels.board.zoomReset}
            title={labels.board.zoomReset}
            disabled={nodes.length === 0}
            onClick={() => setZoom(1)}
            className="inline-flex h-6.5 min-w-11 cursor-pointer items-center justify-center rounded-full px-1.5 text-[11px] font-medium tabular-nums text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40"
          >
            {Math.round(scale * 100)}%
          </button>
          <button
            type="button"
            aria-label={labels.board.zoomIn}
            title={labels.board.zoomIn}
            disabled={nodes.length === 0 || scale >= 2}
            onClick={() => setZoom(Math.min(2, Math.round((scale + 0.15) * 100) / 100))}
            className="inline-flex h-6.5 w-6.5 cursor-pointer items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Plus className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
          <button
            type="button"
            aria-label={labels.board.zoomFit}
            title={labels.board.zoomFit}
            disabled={nodes.length === 0}
            onClick={() => setZoom("fit")}
            className="inline-flex h-6.5 w-6.5 cursor-pointer items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Maximize className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
        </div>
      </div>

      {/* Main dotted-grid interactive canvas */}
      {nodes.length === 0 ? showEmptyState && (
        <div className={cn("flex min-h-0 flex-1 items-center justify-center p-6", CANVAS_GRID)}>
          <div className="flex max-w-sm flex-col items-center gap-2 rounded-3xl bg-card px-7 py-6 text-center shadow-[var(--surface-shadow)]">
            <span className="flex h-11 w-11 items-center justify-center rounded-2xl bg-primary/10 text-primary">
              <Sparkles className="h-5 w-5" aria-hidden="true" />
            </span>
            <p className="text-sm font-semibold text-foreground">
              {labels.board.emptyTitle}
            </p>
            <p className="text-xs text-muted-foreground">
              {labels.board.emptyHint}
            </p>
          </div>
        </div>
      ) : (
        <div
          ref={viewportRef}
          role="region"
          tabIndex={0}
          aria-label={labels.board.canvasAria}
          className={cn("flex min-h-0 flex-1 cursor-grab select-none overflow-auto bg-center active:cursor-grabbing focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-primary/40", CANVAS_GRID)}
          onPointerDown={(event) => {
            if (
              event.button !== 0 ||
              event.pointerType === "touch" ||
              (event.target as Element).closest("button")
            ) {
              return;
            }
            const el = event.currentTarget;
            el.setPointerCapture(event.pointerId);
            dragRef.current = {
              id: event.pointerId,
              startX: event.clientX,
              startY: event.clientY,
              scrollLeft: el.scrollLeft,
              scrollTop: el.scrollTop,
            };
          }}
          onPointerMove={(event) => {
            const drag = dragRef.current;
            if (!drag || drag.id !== event.pointerId) return;
            const dx = event.clientX - drag.startX;
            const dy = event.clientY - drag.startY;
            event.currentTarget.scrollLeft = drag.scrollLeft - dx;
            event.currentTarget.scrollTop = drag.scrollTop - dy;
          }}
          onLostPointerCapture={() => {
            dragRef.current = null;
          }}
        >
          <div
            className="m-auto flex-none overflow-clip"
            style={{ width: width * scale, height: height * scale }}
          >
            <div
              className="relative origin-top-left"
              style={{ width, height, transform: `scale(${scale})` }}
            >
              <svg
                width={width}
                height={height}
                aria-hidden="true"
                className="pointer-events-none block"
              >
                <defs>
                  {[
                    [arrowDefault, "var(--foreground)"],
                    [arrowPrimary, "var(--primary)"],
                    [arrowViolet, "#8b5cf6"],
                    [arrowDanger, "var(--destructive)"],
                  ].map(([id, color]) => (
                    <marker
                      key={id}
                      id={id}
                      markerWidth="8"
                      markerHeight="8"
                      refX="7"
                      refY="4"
                      orient="auto"
                      markerUnits="userSpaceOnUse"
                    >
                      <path d="M0 0.5L7.5 4L0 7.5Z" fill={color} />
                    </marker>
                  ))}
                </defs>
                {edges.map((edge) => {
                  const style = edgeStyle(edge);
                  return (
                    <g
                      key={`${edge.from}-${edge.to}`}
                      data-edge-key={`${edge.from}->${edge.to}`}
                      data-edge-inferred={edge.inferred || undefined}
                    >
                      <path
                        d={edge.path}
                        fill="none"
                        stroke={style.stroke}
                        strokeWidth={style.width}
                        vectorEffect="non-scaling-stroke"
                        strokeLinecap="round"
                        strokeDasharray={edge.inferred ? "3 5" : undefined}
                        opacity={style.opacity}
                        markerEnd={`url(#${style.marker})`}
                        className="transition-[opacity,stroke-width] duration-150"
                      />
                    </g>
                  );
                })}
              </svg>

              {/* Edge count pill badges (shown when count > 1) */}
              {edges.map((edge) => {
                if (edge.inferred || edge.count <= 1) return null;
                const style = edgeStyle(edge);
                return (
                  <span
                    key={`badge-${edge.from}-${edge.to}`}
                    aria-hidden="true"
                    data-edge-count={`${edge.from}->${edge.to}`}
                    style={{
                      left: edge.labelX,
                      top: edge.labelY,
                      opacity: style.opacity < 0.3 ? 0.25 : 1,
                    }}
                    className="pointer-events-none absolute -translate-x-1/2 -translate-y-1/2 rounded-full border border-border/70 bg-card px-1.5 py-px font-mono text-[10px] font-semibold tabular-nums leading-none text-foreground/80 shadow-xs"
                  >
                    ×{edge.count}
                  </span>
                );
              })}

              {order.map((idx) => {
                const node = nodes[idx];
                const StatusIcon = STATUS_ICON[node.status];
                const relation = nodeRelation(idx);
                const avatarUrl = resolveAvatarUrl(
                  node.sender.rawId,
                  peerAvatars,
                  node.sender.harnessKind,
                );
                const formattedTime =
                  node.timestamp > 0 ? formatTimestamp(node.timestamp, locale) : "";
                const statusText = statusLabel(node.status);
                // A node can contain several turns. Label only its jump target.
                const message = node.messageId && node.kind !== "delivery" && !node.hasStreaming
                  ? messagesById?.get(node.messageId) : undefined;
                const stage = message && requestStage(message);
                const rootStage = message && rootRequestStage(message);
                const stageText = [
                  stage && labels.direction.stage[stage] !== statusText && labels.direction.stage[stage],
                  rootStage && (locale === "zh-CN" ? "根请求 · " : "Root request · ") + labels.direction.stage[rootStage],
                ].filter(Boolean).join(" · ");
                const first = idx === 0;
                const displayName = node.sender.peer?.display_name?.trim() || node.sender.label;
                const handle = displayName === node.sender.label ? "" : node.sender.label;
                const turnCount = node.turnCount === 1
                  ? labels.board.singleTurn
                  : node.turnCount > 1
                    ? fmt(labels.board.turnCount, { count: node.turnCount })
                    : "";
                const ariaLabel = [
                  displayName,
                  handle,
                  first ? labels.board.firstSpeaker : "",
                  node.peerSessionCount > 1
                    ? fmt(labels.board.sessionTag, { index: node.sessionIndex })
                    : "",
                  turnCount,
                  statusText,
                  stageText,
                  node.snippet,
                  labels.board.jumpHint,
                ]
                  .filter(Boolean)
                  .join(" · ");

                return (
                  <button
                    key={node.id}
                    type="button"
                    data-flow-node-id={node.id}
                    data-message-id={node.messageId}
                    data-message-ids={node.messageIds.join(",")}
                    data-turn-count={node.turnCount}
                    data-status={node.status}
                    data-request-stage={stage}
                    data-root-request-stage={rootStage}
                    data-streaming={node.hasStreaming ? "true" : undefined}
                    data-node-index={idx}
                    ref={(el) => {
                      if (el) buttonRefs.current.set(node.id, el);
                      else buttonRefs.current.delete(node.id);
                    }}
                    style={{
                      left: node.x,
                      top: node.y,
                      width: FLOW_NODE_WIDTH,
                      height: FLOW_NODE_HEIGHT,
                    }}
                    aria-label={ariaLabel}
                    title={ariaLabel}
                    onMouseEnter={() => setHoverId(node.id)}
                    onMouseLeave={() => setHoverId(null)}
                    onFocus={() => setFocusId(node.id)}
                    onBlur={() => setFocusId(null)}
                    onClick={() => onSelectNode(node)}
                    className={cn(
                      "group absolute flex cursor-pointer flex-col rounded-xl border bg-card px-3.5 py-3 text-left text-foreground shadow-[var(--surface-shadow)] transition-[border-color,box-shadow,opacity] duration-150 hover:border-primary/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary",
                      STATUS_BORDER[node.status],
                      first && "border-primary/60",
                      relation === "dim" && "opacity-45",
                      relation === "neighbor" && "ring-1 ring-border",
                      relation === "active" && "ring-2 ring-primary/65 shadow-[var(--overlay-shadow)]",
                    )}
                  >
                    <span className="flex min-w-0 items-center gap-2.5">
                      <span aria-hidden="true" className="shrink-0">
                        {node.sender.isHuman || node.sender.isSystem || node.sender.isUnknown ? (
                          <span
                            aria-hidden="true"
                            className={cn(
                              "flex size-8 items-center justify-center rounded-[10px]",
                              node.sender.isHuman ? "bg-primary/12 text-primary" : "bg-muted text-muted-foreground",
                            )}
                          >
                            {node.sender.isHuman ? <User className="size-4" /> : <Terminal className="size-4" />}
                          </span>
                        ) : (
                          <span className={cn(
                            "flex size-8 items-center justify-center overflow-hidden rounded-[10px] text-foreground [&_.peer-avatar]:inline-flex [&_.peer-avatar]:items-center [&_.peer-avatar]:justify-center [&_img]:size-full [&_img]:object-cover",
                            avatarTone(node.sender.rawId),
                          )}>
                            <PeerAvatar
                              peerId={node.sender.rawId}
                              harnessKind={node.sender.harnessKind}
                              avatarUrl={avatarUrl}
                              size={26}
                            />
                          </span>
                        )}
                      </span>
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate text-[15px] font-semibold leading-tight text-foreground">
                          {displayName}
                        </span>
                        {(handle || node.peerSessionCount > 1) && (
                          <span className="mt-0.5 flex min-w-0 items-baseline gap-1.5 text-[10px] leading-tight text-muted-foreground">
                            {handle && <span className="truncate font-mono">{handle}</span>}
                            {node.peerSessionCount > 1 && (
                              <span className="shrink-0">
                                {fmt(labels.board.sessionTag, { index: node.sessionIndex })}
                              </span>
                            )}
                          </span>
                        )}
                      </span>
                      <span
                        className={cn(
                          "inline-flex shrink-0 items-center gap-1 rounded-full bg-current/8 px-1.5 py-0.5 text-[10px] font-semibold leading-4",
                          STATUS_ICON_CLASS[node.status],
                        )}
                      >
                        <StatusIcon className="size-3 shrink-0" aria-hidden="true" />
                        {statusText}
                      </span>
                    </span>

                    <span className="mt-2 line-clamp-2 min-w-0 break-words text-[13px] leading-[1.35] text-foreground/85">
                      {stageText && <span className="text-xs text-muted-foreground">{stageText} · </span>}
                      {node.snippet || node.model || "…"}
                    </span>

                    <span className="mt-auto flex min-w-0 items-center gap-2 pt-1.5 text-[11px] leading-tight text-muted-foreground">
                      {first && (
                        <span className="inline-flex shrink-0 items-center gap-1 font-semibold text-primary">
                          <Flag className="size-3" aria-hidden="true" />
                          {labels.board.firstSpeaker}
                        </span>
                      )}
                      {turnCount && <span className="shrink-0 tabular-nums">{turnCount}</span>}
                      {formattedTime && <span className="truncate tabular-nums">{formattedTime}</span>}
                      <span className="ml-auto flex shrink-0 items-center gap-1.5">
                        {node.tokenTotal > 0 && (
                          <span className="inline-flex items-center gap-0.5 tabular-nums">
                            <Database className="size-2.5" aria-hidden="true" />
                            {node.tokenEstimated ? labels.usageEstimatedPrefix : ""}
                            {formatCompactTokens(node.tokenTotal)}
                          </span>
                        )}
                        <CornerUpRight className="size-3 opacity-65 group-hover:text-primary group-hover:opacity-100" aria-hidden="true" />
                      </span>
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      )}

      {/* Compact inline approvals strip if the room has pending blue-dot approvals */}
      {approvalsNode && (
        <div className="max-h-[34%] shrink-0 overflow-y-auto border-t border-border/50 bg-background px-4 py-2">
          {approvalsNode}
        </div>
      )}

      {/* Subtle bottom trace & hint bar */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-t border-border/40 bg-card px-4 py-1.5 text-[11px] text-muted-foreground">
        {directNeighbors ? (
          <div className="flex flex-wrap items-center gap-3">
            <span className="inline-flex items-center gap-1 font-medium text-primary">
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
              {labels.board.upstream} {directNeighbors.parents.size}
            </span>
            <span className="inline-flex items-center gap-1 font-medium text-violet-600 dark:text-violet-400">
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
              {labels.board.downstream} {directNeighbors.children.size}
            </span>
            <span className="text-muted-foreground/80">{labels.board.jumpHint}</span>
          </div>
        ) : (
          <span>{labels.board.hint}</span>
        )}
        {hasInferred && (
          <span className="inline-flex shrink-0 items-center gap-1.5">
            <span aria-hidden="true" className="w-4 border-t-2 border-dashed border-current" />
            {labels.board.inferredLink}
          </span>
        )}
      </div>
    </div>
  );
}
