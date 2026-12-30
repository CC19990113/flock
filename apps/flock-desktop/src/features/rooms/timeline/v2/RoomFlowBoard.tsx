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
  CirclePlay,
  Clock,
  Database,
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
  traceFlowGraph,
  type FlowEdge,
  type FlowNode,
  type FlowNodeStatus,
  type RoomFlowGraph,
} from "./flowGraph";
import type { TimelineV2Labels } from "./labels";
import { resolveAvatarUrl } from "./sender";
import { formatCompactTokens } from "./tokenUsage";

export interface RoomFlowBoardProps {
  graph: RoomFlowGraph;
  peerAvatars?: Record<string, string>;
  locale: string;
  labels: TimelineV2Labels;
  t: Messages;
  viewSwitcher: ReactNode;
  approvalsNode?: ReactNode;
  onSelectNode: (node: FlowNode) => void;
  className?: string;
}

const STATUS_ORDER: readonly FlowNodeStatus[] = [
  "running",
  "delivering",
  "failed",
  "completed",
  "sent",
];

const STATUS_ICON = {
  running: CirclePlay,
  delivering: Clock,
  failed: CircleAlert,
  completed: CircleCheck,
  sent: Send,
} satisfies Record<FlowNodeStatus, typeof CircleCheck>;

const STATUS_BAR_CLASS: Record<FlowNodeStatus, string> = {
  running: "border-l-primary",
  delivering: "border-l-amber-500",
  failed: "border-l-destructive",
  completed: "border-l-emerald-500",
  sent: "border-l-[#6366f1]",
};

const STATUS_TINT_CLASS: Record<FlowNodeStatus, string> = {
  running: "bg-primary/[0.04] ring-1 ring-primary/35",
  delivering: "bg-amber-500/[0.05] ring-1 ring-amber-500/35",
  failed: "bg-destructive/[0.05] ring-1 ring-destructive/40",
  completed: "",
  sent: "bg-[#6366f1]/[0.04]",
};

const STATUS_ICON_CLASS: Record<FlowNodeStatus, string> = {
  running: "text-primary",
  delivering: "text-amber-600 dark:text-amber-400",
  failed: "text-destructive",
  completed: "text-emerald-600 dark:text-emerald-400",
  sent: "text-[#6366f1] dark:text-[#818cf8]",
};

export function RoomFlowBoard({
  graph,
  peerAvatars,
  locale,
  labels,
  viewSwitcher,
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
    moved: boolean;
  } | null>(null);
  const didDragRef = useRef(false);
  const initializedRef = useRef(false);
  const cycleCursorRef = useRef<Record<string, number>>({});

  const [hoverIndex, setHoverIndex] = useState<number | null>(null);
  const [zoom, setZoom] = useState<number | "fit" | "auto">("auto");
  const [fit, setFit] = useState(1);

  const { nodes, order, edges, width, height, counts } = graph;
  const scale =
    zoom === "auto"
      ? Math.max(0.58, Math.min(1, fit))
      : zoom === "fit"
        ? fit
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
      if (!initializedRef.current) {
        initializedRef.current = true;
        const effectiveScale = Math.max(0.58, Math.min(1, Math.max(0.35, nextFit)));
        if (height * effectiveScale > el.clientHeight) {
          el.scrollTop = Math.max(0, height * effectiveScale - el.clientHeight);
        }
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [nodes.length, width, height]);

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

  const activeTrace = useMemo(
    () => (hoverIndex !== null ? traceFlowGraph(nodes, hoverIndex) : null),
    [nodes, hoverIndex],
  );

  function statusLabel(status: FlowNodeStatus): string {
    switch (status) {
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
    }
  }

  function edgeStyle(edge: FlowEdge) {
    if (hoverIndex !== null && activeTrace) {
      if (edge.from === hoverIndex) {
        return { stroke: "#8b5cf6", marker: arrowViolet, opacity: 1, width: 2.3 };
      }
      if (edge.to === hoverIndex) {
        return { stroke: "var(--primary)", marker: arrowPrimary, opacity: 1, width: 2.3 };
      }
      if (activeTrace.downstream.has(edge.from) && activeTrace.downstream.has(edge.to)) {
        return { stroke: "#8b5cf6", marker: arrowViolet, opacity: 0.72, width: 1.8 };
      }
      if (activeTrace.upstream.has(edge.from) && activeTrace.upstream.has(edge.to)) {
        return { stroke: "var(--primary)", marker: arrowPrimary, opacity: 0.72, width: 1.8 };
      }
      return { stroke: "var(--muted-foreground)", marker: arrowDefault, opacity: 0.14, width: 1.5 };
    }
    if (edge.failed) {
      return { stroke: "var(--destructive)", marker: arrowDanger, opacity: 0.9, width: 1.8 };
    }
    if (edge.active) {
      return { stroke: "var(--primary)", marker: arrowPrimary, opacity: 0.9, width: 1.8 };
    }
    return { stroke: "var(--muted-foreground)", marker: arrowDefault, opacity: 0.65, width: 1.6 };
  }

  function nodeRelation(idx: number): "active" | "upstream" | "downstream" | "dim" | "none" {
    if (!activeTrace || hoverIndex === null) return "none";
    if (idx === hoverIndex) return "active";
    if (activeTrace.upstream.has(idx)) return "upstream";
    if (activeTrace.downstream.has(idx)) return "downstream";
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
      {nodes.length === 0 ? (
        <div className="flex min-h-0 flex-1 items-center justify-center bg-background bg-[radial-gradient(var(--border-strong)_0.8px,transparent_1px)] bg-[length:16px_16px] p-6">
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
          className="flex min-h-0 flex-1 cursor-grab select-none overflow-auto bg-background bg-[radial-gradient(var(--border-strong)_0.8px,transparent_1px)] bg-[length:16px_16px] bg-center active:cursor-grabbing focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-primary/40"
          onPointerDown={(event) => {
            if (
              event.button !== 0 ||
              event.pointerType === "touch" ||
              (event.target as Element).closest("button")
            ) {
              return;
            }
            const el = event.currentTarget;
            didDragRef.current = false;
            el.setPointerCapture(event.pointerId);
            dragRef.current = {
              id: event.pointerId,
              startX: event.clientX,
              startY: event.clientY,
              scrollLeft: el.scrollLeft,
              scrollTop: el.scrollTop,
              moved: false,
            };
          }}
          onPointerMove={(event) => {
            const drag = dragRef.current;
            if (!drag || drag.id !== event.pointerId) return;
            const dx = event.clientX - drag.startX;
            const dy = event.clientY - drag.startY;
            if (!drag.moved && Math.hypot(dx, dy) > 5) {
              drag.moved = true;
              didDragRef.current = true;
            }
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
                    [arrowDefault, "var(--muted-foreground)"],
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
                    <g key={`${edge.from}-${edge.to}`} data-edge-key={`${edge.from}->${edge.to}`}>
                      <path
                        d={edge.path}
                        fill="none"
                        stroke={style.stroke}
                        strokeWidth={style.width}
                        strokeLinecap="round"
                        strokeDasharray={edge.active ? "6 4" : undefined}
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
                if (edge.count <= 1) return null;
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
                const ariaLabel = [
                  node.sender.label,
                  node.peerSessionCount > 1
                    ? fmt(labels.board.sessionTag, { index: node.sessionIndex })
                    : "",
                  node.turnCount > 1
                    ? fmt(labels.board.turnCount, { count: node.turnCount })
                    : "",
                  statusText,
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
                    onMouseEnter={() => setHoverIndex(idx)}
                    onMouseLeave={() => setHoverIndex(null)}
                    onFocus={() => setHoverIndex(idx)}
                    onBlur={() => setHoverIndex(null)}
                    onClick={() => {
                      if (didDragRef.current) {
                        didDragRef.current = false;
                        return;
                      }
                      onSelectNode(node);
                    }}
                    className={cn(
                      "absolute flex cursor-pointer flex-col justify-between rounded-2xl border-l-[3px] bg-card px-3 py-2 text-left text-foreground shadow-[var(--surface-shadow)] transition-[box-shadow,opacity,transform] duration-150 hover:shadow-[var(--overlay-shadow)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary",
                      STATUS_BAR_CLASS[node.status],
                      STATUS_TINT_CLASS[node.status],
                      node.kind === "delivery" && "border-dashed",
                      relation === "dim" && "opacity-45",
                      relation === "upstream" && "outline-1 outline-primary/70",
                      relation === "downstream" && "outline-1 outline-violet-500/70",
                      relation === "active" &&
                        "outline-2 outline-offset-1 outline-primary shadow-[var(--overlay-shadow)]",
                    )}
                  >
                    {/* Row 1: avatar + sender + optional session/turn badge + latest time */}
                    <div className="flex w-full min-w-0 items-center justify-between gap-1.5">
                      <div className="flex min-w-0 items-center gap-1.5">
                        {node.sender.isHuman ? (
                          <span
                            aria-hidden="true"
                            className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[#6366f1]/15 text-[#6366f1]"
                          >
                            <User className="h-2.5 w-2.5" />
                          </span>
                        ) : node.sender.isSystem || node.sender.isUnknown ? (
                          <span
                            aria-hidden="true"
                            className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground"
                          >
                            <Terminal className="h-2.5 w-2.5" />
                          </span>
                        ) : (
                          <PeerAvatar
                            peerId={node.sender.rawId}
                            harnessKind={node.sender.harnessKind}
                            avatarUrl={avatarUrl}
                            size={18}
                          />
                        )}
                        <span className="truncate text-[12px] font-semibold text-foreground">
                          {node.sender.label}
                        </span>
                        {node.peerSessionCount > 1 && (
                          <span className="shrink-0 rounded bg-violet-500/12 px-1 py-px font-mono text-[9px] font-medium text-violet-700 dark:text-violet-300">
                            {fmt(labels.board.sessionTag, { index: node.sessionIndex })}
                          </span>
                        )}
                      </div>
                      <div className="flex shrink-0 items-center gap-1">
                        {node.turnCount > 1 && (
                          <span className="rounded-full bg-muted px-1.5 py-px text-[9px] font-medium tabular-nums text-muted-foreground">
                            {fmt(labels.board.turnCount, { count: node.turnCount })}
                          </span>
                        )}
                        <span className="text-[10px] tabular-nums text-muted-foreground/75">
                          {formattedTime}
                        </span>
                      </div>
                    </div>

                    {/* Row 2: Latest single-line content preview */}
                    <div className="flex min-w-0 items-center gap-1.5">
                      <p className="min-w-0 flex-1 truncate text-[12px] leading-snug text-foreground/80">
                        {node.snippet || (node.model ? node.model : "…")}
                      </p>
                    </div>

                    {/* Row 3: Status pill + total tokens */}
                    <div className="flex w-full min-w-0 items-center justify-between gap-2 text-[11px]">
                      <span
                        className={cn(
                          "inline-flex min-w-0 items-center gap-1 font-medium",
                          STATUS_ICON_CLASS[node.status],
                        )}
                      >
                        {node.status === "running" ? (
                          <span
                            aria-hidden="true"
                            className="h-1.5 w-1.5 shrink-0 rounded-full bg-current animate-pulse"
                          />
                        ) : (
                          <StatusIcon className="h-3 w-3 shrink-0" aria-hidden="true" />
                        )}
                        <span className="truncate">{statusText}</span>
                      </span>
                      {node.tokenTotal > 0 && (
                        <span className="inline-flex shrink-0 items-center gap-0.5 text-[10px] tabular-nums text-muted-foreground/80">
                          <Database className="h-2.5 w-2.5 opacity-75" aria-hidden="true" />
                          <span>
                            {node.tokenEstimated
                              ? `${labels.usageEstimatedPrefix}${formatCompactTokens(node.tokenTotal)}`
                              : formatCompactTokens(node.tokenTotal)}
                          </span>
                        </span>
                      )}
                    </div>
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
      <div className="flex shrink-0 items-center justify-between gap-3 border-t border-border/40 bg-card px-4 py-1.5 text-[11px] text-muted-foreground">
        {activeTrace && hoverIndex !== null ? (
          <div className="flex flex-wrap items-center gap-3">
            <span className="inline-flex items-center gap-1 font-medium text-primary">
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
              {labels.board.upstream} {activeTrace.upstream.size}
            </span>
            <span className="inline-flex items-center gap-1 font-medium text-violet-600 dark:text-violet-400">
              <ArrowRight className="h-3 w-3" aria-hidden="true" />
              {labels.board.downstream} {activeTrace.downstream.size}
            </span>
            <span className="text-muted-foreground/80">{labels.board.jumpHint}</span>
          </div>
        ) : (
          <span>{labels.board.hint}</span>
        )}
      </div>
    </div>
  );
}
