import { useLayoutEffect, useRef, useState, type PointerEvent, type RefObject } from "react";
import { dagViewport, NODE_HEIGHT, NODE_WIDTH, type DagStatus, type GoalDag } from "../goalDag";
import { usePreferences } from "../PreferencesContext";

interface MinimapProps {
  graph: GoalDag;
  statuses: DagStatus[];
  selectedId: string | null;
  viewport: RefObject<HTMLDivElement | null>;
  scale: number;
}

// Shapes use a unit square so the overview can stretch a long chain along
// the available width without making its single row too thin to recognize.
const symbols: Record<DagStatus, string> = {
  pending: "M0 0H1V1H0Z",
  blocked: "M0 .32H1V.68H0Z",
  locked: "M.2 0H.8V.45H1V1H0V.45H.2Z",
  paused: "M0 0H.38V1H0ZM.62 0H1V1H.62Z",
  approval: "M.5 0L1 .5L.5 1L0 .5Z",
  running: "M0 0L1 .5L0 1Z",
  needs_input: "M.5 0L1 .5L.5 1L0 .5Z",
  needs_review: "M0 0H1V.65L.5 1L0 .65Z",
  done: "M0 0H1V1H0Z",
  failed: "M.5 0L1 1H0Z",
  cancelled: "M0 0H1V1H0ZM0 1L1 0",
  unknown: "M0 0H.4V1H0ZM.6 0H1V1H.6Z",
};

type MapPointer = PointerEvent<SVGSVGElement>;
type Frame = NonNullable<ReturnType<typeof dagViewport>>;

function position(event: MapPointer) {
  const rect = event.currentTarget.getBoundingClientRect();
  if (![rect.width, rect.height].every(n => Number.isFinite(n) && n > 0) ||
      ![rect.left, rect.top, event.clientX, event.clientY].every(Number.isFinite)) return null;
  return { x: (event.clientX - rect.left) / rect.width, y: (event.clientY - rect.top) / rect.height };
}

export function GoalDagMinimap({ graph, statuses, selectedId, viewport, scale }: MinimapProps) {
  const { t } = usePreferences();
  const { width, height, nodes, edges } = graph;
  const [frame, setFrame] = useState<Frame | null>(null);
  const drag = useRef<{ id: number; x: number; y: number; tap: { x: number; y: number } | null } | null>(null);

  // Scroll updates stay local to the map. Read the actual scrollport to
  // include platform scrollbar widths and CSS constraints at every zoom.
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const sync = () => setFrame(dagViewport(el));
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(el);
    el.addEventListener("scroll", sync, { passive: true });
    return () => {
      observer.disconnect();
      el.removeEventListener("scroll", sync);
    };
  }, [viewport, width, height, scale]);

  if (!frame) return null;

  function pan(event: MapPointer) {
    const el = viewport.current;
    const grab = drag.current;
    if (!el || grab?.id !== event.pointerId) return;
    const point = position(event);
    if (!point) return;
    el.scrollLeft = (point.x - grab.x) * el.scrollWidth;
    el.scrollTop = (point.y - grab.y) * el.scrollHeight;
    setFrame(dagViewport(el));
  }

  function start(event: MapPointer) {
    const el = viewport.current;
    if (!el || event.button !== 0 || !event.isPrimary) return;
    const box = dagViewport(el);
    if (!box) return;
    const point = position(event);
    if (!point) return;
    const { x, y } = point;
    const inside = x >= box.x && x <= box.x + box.width && y >= box.y && y <= box.y + box.height;
    // Let a swipe outside the frame scroll the page. Only a tap jumps.
    const tap = event.pointerType === "touch" && !inside ? { x: event.clientX, y: event.clientY } : null;
    if (!tap) event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = {
      id: event.pointerId, tap,
      x: inside ? x - box.x : box.width / 2,
      y: inside ? y - box.y : box.height / 2,
    };
    if (!inside && !tap) pan(event);
  }

  function move(event: MapPointer, end = false) {
    const grab = drag.current;
    if (!grab || grab.id !== event.pointerId) return;
    if (grab.tap) {
      if (Math.hypot(event.clientX - grab.tap.x, event.clientY - grab.tap.y) > 8) {
        drag.current = null;
      } else if (end) pan(event);
    } else if (!end) pan(event);
  }

  function release(event: MapPointer) {
    if (drag.current?.id === event.pointerId) drag.current = null;
  }

  const aspect = width / height;
  const label = t.goals.dag.minimap;
  return (
    <div className="goal-dag-minimap" title={label}
      style={{ flexBasis: Math.max(154, aspect * 155), height: Math.max(40, Math.min(106, 104 / Math.sqrt(aspect))) }}>
      <svg role="img" aria-label={label} focusable="false"
        viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none"
        onPointerDown={start}
        onPointerMove={event => move(event)}
        onPointerUp={event => { move(event, true); release(event); }}
        onPointerCancel={release}
        onLostPointerCapture={release}
      >
        <title>{label}</title>
        <g className="goal-dag-mini-content">
          {edges.length <= nodes.length * 2 && edges.map((edge) => (
            <path key={`${edge.from}-${edge.to}`} className="goal-dag-mini-edge" d={edge.path} />
          ))}
          {nodes.map((node, i) => (
            <path key={node.id} data-status={statuses[i]}
              className={`goal-dag-mini-node${node.id === selectedId ? " selected" : ""}`}
              transform={`translate(${node.x} ${node.y}) scale(${NODE_WIDTH} ${NODE_HEIGHT})`}
              d={symbols[statuses[i]]} />
          ))}
        </g>
        <rect className="goal-dag-mini-frame"
          rx={4} ry={4}
          x={frame.x * width} y={frame.y * height} width={frame.width * width} height={frame.height * height} />
      </svg>
    </div>
  );
}
