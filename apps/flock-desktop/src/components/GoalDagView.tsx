import {
  useId,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type Ref,
} from "react";
import {
  ArrowDown,
  ArrowRight,
  BookOpen,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleHelp,
  CirclePlay,
  CircleX,
  Clock,
  Expand,
  Shrink,
  LockKeyhole,
  Maximize,
  MessageCircleQuestion,
  Minus,
  Pause,
  Plus,
  ShieldCheck,
  Search,
  TriangleAlert,
  Workflow,
  X,
} from "lucide-react";
import { formatDateTime } from "../api";
import {
  dagBlockers,
  dagCenter,
  findDagMatches,
  nextDagNode,
  summarizeDag,
  NODE_HEIGHT,
  NODE_WIDTH,
  traceDag,
  type DagBlocker,
  type GoalDag,
} from "../goalDag";
import { formatCounts } from "../formatCounts";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import type { GoalStatus } from "../types";
import { guardActivation, ignoreKey } from "./ui/keyboard";
import { GoalDagMinimap } from "./GoalDagMinimap";
import "./GoalDagView.css";

const statusIcons = {
  pending: CircleDashed,
  blocked: Clock,
  locked: LockKeyhole,
  paused: Pause,
  approval: ShieldCheck,
  running: CirclePlay,
  needs_input: MessageCircleQuestion,
  needs_review: ShieldCheck,
  failed: CircleAlert,
  cancelled: CircleX,
  done: CircleCheck,
  unknown: CircleHelp,
};

export interface GoalDagHandle {
  locate: (id: string) => void;
}

interface GoalDagProps {
  ref?: Ref<GoalDagHandle>;
  goalId: string;
  goalTitle: string;
  goalStatus?: GoalStatus;
  graph: GoalDag;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onOpenTask: (id: string) => void;
}

const GOAL_DAG_DOCS_URL = {
  zh: "https://cc19990113.github.io/flock/docs/tools/goal-dag/",
  en: "https://cc19990113.github.io/flock/docs/en/tools/goal-dag/",
};

function goalDagDocsUrl(locale: string): string {
  return locale.startsWith("zh") ? GOAL_DAG_DOCS_URL.zh : GOAL_DAG_DOCS_URL.en;
}

export function GoalDagView(props: GoalDagProps) {
  const { t, resolvedLocale } = usePreferences();
  // Discard the whole interaction state (including the native dialog and
  // scroll observers) on a goal switch or when the last task disappears.
  if (!props.graph.nodes.length) {
    return (
      <div className="goal-dag-empty">
        <span>{t.goals.dag.empty}</span>
        <a
          href={goalDagDocsUrl(resolvedLocale)}
          target="_blank"
          rel="noopener noreferrer"
          onClick={handleExternalLinkClick}
          className="goal-dag-docs-link"
        >
          <BookOpen size={12} aria-hidden="true" />
          <span>{resolvedLocale.startsWith("zh") ? "Goal DAG 文档" : "Goal DAG Docs"}</span>
        </a>
      </div>
    );
  }
  return <GoalDagPanel key={props.goalId} {...props} />;
}

function GoalDagPanel({ ref, goalTitle, goalStatus, graph, selectedId, onSelect, onOpenTask }: GoalDagProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.goals.dag;
  const { nodes, order, edges, width, height } = graph;
  const { statuses, groups, visible } = useMemo(() => summarizeDag(graph, goalStatus), [graph, goalStatus]);
  const blockers = useMemo(() => dagBlockers(graph), [graph]);
  const heading = useId();
  const arrow = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const [expanded, setExpanded] = useState(false);
  const placeholder = useRef(0);
  const entrySelection = useRef<string | null>(null);
  const returnTo = useRef<"toggle" | { task: string } | null>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  const drag = useRef<{ id: number; x: number; y: number } | null>(null);
  const [hover, setHover] = useState<string | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [zoom, setZoom] = useState<number | "fit" | "auto">("auto");
  const [fit, setFit] = useState(1);
  const center = useRef({ x: 0, y: height / 2 });
  const positioned = useRef(false);
  const pendingCenter = useRef<{ id: string; keepInput: boolean } | null>(null);
  const scale = zoom === "auto" ? Math.max(0.82, fit) : zoom === "fit" ? fit : zoom;

  useLayoutEffect(() => {
    if (hover && !buttons.current.has(hover)) setHover(null);
    if (focus && !buttons.current.has(focus)) setFocus(null);
  }, [nodes, hover, focus]);

  function rememberCenter(el: HTMLDivElement) {
    center.current = {
      x: dagCenter(el.scrollLeft, el.clientWidth, width, scale, center.current.x),
      y: dagCenter(el.scrollTop, el.clientHeight, height, scale, center.current.y),
    };
  }

  function changeView(task?: string) {
    const el = viewport.current;
    if (el) rememberCenter(el);
    if (expanded) {
      returnTo.current = task ? { task } : "toggle";
      // Bring a newly selected task back into the narrower inline view,
      // unless the user has already panned away from it.
      const node = nodes.find((n) => n.id === selectedId);
      if (el && node && selectedId !== entrySelection.current) {
        const x = node.x + NODE_WIDTH / 2;
        const y = node.y + NODE_HEIGHT / 2;
        if (x * scale >= el.scrollLeft && x * scale <= el.scrollLeft + el.clientWidth &&
            y * scale >= el.scrollTop && y * scale <= el.scrollTop + el.clientHeight) {
          center.current = { x, y };
        }
      }
    } else {
      entrySelection.current = selectedId;
      placeholder.current = toggle.current?.closest(".goal-dag")?.getBoundingClientRect().height ?? 0;
    }
    drag.current = null;
    setHover(null);
    setFocus(null);
    setExpanded(!expanded);
  }

  useLayoutEffect(() => {
    const modal = dialog.current;
    if (!modal) return;
    modal.showModal();
    toggle.current?.focus({ preventScroll: true });
    return () => modal.close();
  }, [expanded]);

  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el) return;
    const measure = () => {
      if (el.offsetWidth > 2 && el.offsetHeight > 2) {
        if (!positioned.current) {
          // Start wide graphs at their first column, but zoom a fully visible graph around its center.
          center.current.x = width * scale <= el.clientWidth ? width / 2 : 0;
          positioned.current = true;
        }
        setFit(Math.min(1, (el.offsetWidth - 2) / width, (el.offsetHeight - 2) / height));
        el.scrollLeft = center.current.x * scale - el.clientWidth / 2;
        el.scrollTop = center.current.y * scale - el.clientHeight / 2;
      }
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [expanded, width, height, scale]);

  function centerNode(id: string, keepInput = false) {
    const button = buttons.current.get(id);
    const el = viewport.current;
    if (!button || !el) return;
    if (keepInput) {
      // Enter can be repeated. Pan just the canvas so the input stays visible.
      el.scrollLeft = (button.offsetLeft + NODE_WIDTH / 2) * scale - el.clientWidth / 2;
      el.scrollTop = (button.offsetTop + NODE_HEIGHT / 2) * scale - el.clientHeight / 2;
    } else {
      button.focus({ preventScroll: true });
      button.scrollIntoView({ block: "center", inline: "center" });
    }
    // ResizeObserver may run before the queued scroll event on a zoom change.
    rememberCenter(el);
  }

  function moveNode(index: number, key: string) {
    if (key === "Home") return order[0];
    if (key === "End") return order[order.length - 1];
    const current = nodes[index];
    const horizontal = key === "ArrowLeft" || key === "ArrowRight";
    const sign = key === "ArrowLeft" || key === "ArrowUp" ? -1 : 1;
    let best: { index: number; score: number } | null = null;
    for (const candidate of order) {
      if (candidate === index) continue;
      const node = nodes[candidate];
      const primary = horizontal ? node.x - current.x : node.y - current.y;
      if (primary * sign <= 0) continue;
      const secondary = horizontal ? Math.abs(node.y - current.y) : Math.abs(node.x - current.x);
      const score = Math.abs(primary) + secondary * 0.45;
      if (!best || score < best.score) best = { index: candidate, score };
    }
    return best?.index;
  }

  // Focus after the dialog has closed and the inline controls exist again.
  useLayoutEffect(() => {
    const destination = returnTo.current;
    if (!expanded && destination) {
      returnTo.current = null;
      if (destination === "toggle") toggle.current?.focus({ preventScroll: true });
      else onOpenTask(destination.task);
    }
    const modal = dialog.current;
    if (modal && !modal.contains(document.activeElement)) toggle.current?.focus({ preventScroll: true });
    if (pendingCenter.current) {
      const { id, keepInput } = pendingCenter.current;
      pendingCenter.current = null;
      centerNode(id, keepInput);
    }
  });

  function locate(id: string, keepInput = false) {
    setHover(null);
    onSelect(id);
    if (scale < 0.82) {
      pendingCenter.current = { id, keepInput };
      setZoom(1);
    } else {
      centerNode(id, keepInput);
    }
  }
  useImperativeHandle(ref, () => ({ locate }));

  const selected = nodes.find((node) => node.id === selectedId);
  const tabStop = focus ?? selected?.id ?? nodes[order[0]].id;
  const active = nodes.findIndex((node) => node.id === (hover ?? focus ?? selectedId));
  const trace = active >= 0 ? traceDag(nodes, active) : null;
  const activeBlocker = blockers[active];
  const searchNeedle = query.trim();
  const matches = useMemo(() => findDagMatches(graph, searchNeedle), [graph, searchNeedle]);
  const matchSet = useMemo(() => new Set(matches), [matches]);
  const currentMatch = matches.findIndex((i) => nodes[i].id === selectedId);

  const issues = nodes.filter((node) => node.issues.size);
  const progress = fmt(t.goals.progressLabel, { done: groups.done.length, total: nodes.length });

  function cycle(candidates: number[], keepInput = false) {
    const next = nextDagNode(nodes, candidates, selectedId);
    if (next) locate(next.id, keepInput);
  }

  function clearSearch() {
    setQuery("");
    searchInput.current?.focus();
  }

  function blockerLabel(blocker: DagBlocker | null) {
    if (!blocker) return "";
    const taskNames = blocker.nodes.map((i) => `[${nodes[i].key}]`).join(", ");
    switch (blocker.reason) {
      case "failed": return fmt(labels.blockedByFailed, { tasks: taskNames });
      case "cancelled": return fmt(labels.blockedByCancelled, { tasks: taskNames });
      case "dependency": return fmt(labels.blockedByDependency, { tasks: taskNames });
      case "locked": return fmt(labels.blockedByLock, { holder: blocker.lockHolder ?? "?" });
      case "invalid": return labels.blockedByInvalid;
    }
  }

  function edgeClass(from: number, to: number) {
    if (!trace) return "";
    if (to === active) return "upstream direct";
    if (from === active) return "downstream direct";
    if (trace.upstream.has(to)) return "upstream";
    if (trace.downstream.has(from)) return "downstream";
    return "dim";
  }

  function nodeClass(i: number) {
    if (!trace) return "";
    if (active === i) return "active";
    if (trace.upstream.has(i)) return nodes[active].parents.includes(i) ? "upstream direct" : "upstream";
    if (trace.downstream.has(i)) return nodes[active].children.includes(i) ? "downstream direct" : "downstream";
    return "dim";
  }

  function searchClass(index: number) {
    if (!searchNeedle) return "";
    return matchSet.has(index) ? "search-hit" : "search-dim";
  }

  function searchEdgeClass(from: number, to: number) {
    if (!searchNeedle) return "";
    return matchSet.has(from) || matchSet.has(to) ? "search-hit" : "search-dim";
  }

  const panel = (
    <section className="goal-dag" aria-labelledby={expanded ? undefined : heading}
      onKeyDown={(event) => {
        if (expanded) event.stopPropagation();
        if (event.defaultPrevented) return;
        if (ignoreKey(event) || (event.repeat && event.key === "Escape")) {
          if (event.key === "Escape") event.preventDefault();
          return;
        }
        if (event.altKey || event.ctrlKey || event.metaKey) return;
        if (event.key === "Escape") {
          if (query) {
            event.stopPropagation();
            event.preventDefault();
            clearSearch();
            return;
          }
          if (expanded) {
            event.preventDefault();
            changeView();
            return;
          }
          if (selected) {
            event.preventDefault();
            event.stopPropagation();
          }
          onSelect(null);
          setHover(null);
          // The focused button is still the tab stop until blur.
          const focused = nodes.find(node => buttons.current.get(node.id) === document.activeElement);
          setFocus(focused?.id ?? null);
        }
        if (expanded && event.key === "Tab") {
          const items = event.currentTarget.querySelectorAll<HTMLElement>(
            "button:enabled:not([tabindex='-1']), input:enabled, summary, [tabindex='0']:not(:disabled)"
          );
          const first = items[0];
          const last = items[items.length - 1];
          if (event.target === (event.shiftKey ? first : last)) {
            event.preventDefault();
            (event.shiftKey ? last : first).focus();
          }
        }
        if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) {
          const button = (event.target as HTMLElement).closest<HTMLButtonElement>(".goal-dag-node");
          const index = button?.dataset.nodeIndex ? Number(button.dataset.nodeIndex) : -1;
          if (index >= 0 && !event.shiftKey) {
            event.preventDefault();
            event.stopPropagation();
            const next = moveNode(index, event.key);
            if (next !== undefined) {
              onSelect(nodes[next].id);
              centerNode(nodes[next].id);
            }
          }
        }
      }}
    >
      <div className="goal-dag-bar">
        <h3 id={heading}>
          <Workflow size={15} />{labels.heading}
          {expanded && <span className="goal-dag-title" title={goalTitle}>{goalTitle}</span>}
        </h3>
        <span className="goal-dag-progress">{progress}</span>
        {!expanded && (
          <a
            href={goalDagDocsUrl(resolvedLocale)}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
            className="goal-dag-docs-link"
            title={resolvedLocale.startsWith("zh") ? "查看 Goal DAG 字段与审批门禁文档" : "Open Goal DAG & approval gate docs"}
          >
            <BookOpen size={12} aria-hidden="true" />
            <span>{resolvedLocale.startsWith("zh") ? "文档" : "Docs"}</span>
          </a>
        )}
        <div className="goal-dag-tools">
          <button type="button" title={labels.zoomOut} aria-label={labels.zoomOut}
            disabled={scale <= Math.min(0.3, fit)}
            onClick={() => setZoom(Math.max(Math.min(0.3, fit), scale - 0.2))}>
            <Minus size={14} />
          </button>
          <button type="button" title={labels.reset} aria-label={labels.reset} onClick={() => setZoom(1)}>
            {scale < 0.005 ? "<1" : Math.round(scale * 100)}%
          </button>
          <button type="button" title={labels.zoomIn} aria-label={labels.zoomIn}
            disabled={scale >= 2} onClick={() => setZoom(Math.min(2, scale + 0.2))}>
            <Plus size={14} />
          </button>
          <button type="button" title={labels.fit} aria-label={labels.fit} onClick={() => setZoom("fit")}>
            <Maximize size={14} />
          </button>
          <button type="button" ref={toggle} className="goal-dag-toggle"
            aria-haspopup={expanded ? undefined : "dialog"} title={expanded ? labels.collapse : labels.expand}
            onClick={() => changeView()}>
            {expanded ? <Shrink size={14} /> : <Expand size={14} />}
            {expanded ? labels.collapse : labels.expand}
          </button>
        </div>
      </div>
      <div className="goal-dag-search" role="search" aria-label={labels.search}>
        <Search size={14} aria-hidden="true" />
        <input ref={searchInput} className="goal-dag-search-input" type="search" value={query}
          placeholder={labels.searchPlaceholder} aria-label={labels.search}
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !ignoreKey(event) && !event.repeat) {
              event.preventDefault();
              cycle(matches, true);
            }
          }} />
        <span className="goal-dag-search-count" aria-live="polite">
          {searchNeedle ? formatCounts(labels.searchCount, { matches: matches.length, total: nodes.length })
            : formatCounts(labels.searchAll, { total: nodes.length })}
        </span>
        <span className="goal-dag-search-result" role="status">
          {selected && currentMatch >= 0 && `${currentMatch + 1}/${matches.length} · [${selected.key}] ${selected.task.title}`}
        </span>
        {query && (
          <button type="button" title={labels.clearSearch} aria-label={labels.clearSearch}
            onClick={clearSearch}>
            <X size={14} />
          </button>
        )}
        <button type="button" title={labels.nextMatch} aria-label={labels.nextMatch}
          disabled={!matches.length} onClick={() => cycle(matches)}>
          <ChevronRight size={15} />
        </button>
      </div>
      <div className="goal-dag-track" role="progressbar" aria-label={progress}
        aria-valuemin={0} aria-valuenow={groups.done.length} aria-valuemax={nodes.length} aria-valuetext={progress}>
        <div style={{ width: `${100 * groups.done.length / nodes.length}%` }} />
      </div>
      <div className="goal-dag-summary" role="group" aria-label={labels.distribution}>
        {visible.map((status) => {
          const targets = groups[status];
          const text = t.goals.taskStatuses[status];
          const label = fmt(labels.nextStatus, { status: text, count: targets.length });
          const Icon = statusIcons[status];
          return (
            <button key={status} type="button" data-status={status} title={label} aria-label={label}
              onClick={() => cycle(targets)}>
              <Icon size={13} />{text}<strong>{targets.length}</strong>
            </button>
          );
        })}
      </div>
      {issues.length > 0 && (
        <details className="goal-dag-issues">
          <summary>{fmt(labels.issues, { count: issues.length })}</summary>
          {issues.map((node) => (
            <div key={node.id}>
              <strong>{node.key}</strong> · {[...node.issues].map((issue) => labels[issue]).join(" · ")}
              {node.unresolved.length > 0 && ` (${node.unresolved.join(", ")})`}
            </div>
          ))}
        </details>
      )}
      <div className="goal-dag-viewport" ref={viewport} style={expanded ? undefined : { height: height + 16 }}
        role="region" tabIndex={0} aria-label={labels.canvas}
        onScroll={(event) => rememberCenter(event.currentTarget)}
        onPointerDown={(event) => {
          if (event.button !== 0 || event.pointerType === "touch" || (event.target as Element).closest("button")) return;
          const el = event.currentTarget;
          el.setPointerCapture(event.pointerId);
          drag.current = { id: event.pointerId, x: el.scrollLeft + event.clientX, y: el.scrollTop + event.clientY };
        }}
        onPointerMove={(event) => {
          const start = drag.current;
          if (start?.id !== event.pointerId) return;
          event.currentTarget.scrollLeft = start.x - event.clientX;
          event.currentTarget.scrollTop = start.y - event.clientY;
        }}
        onLostPointerCapture={() => { drag.current = null; }}
      >
        <div className="goal-dag-size" style={{ width: width * scale, height: height * scale }}>
          <div className="goal-dag-plane" style={{ width, height, transform: `scale(${scale})` }}>
            <svg width={width} height={height} aria-hidden="true">
              <defs>
                <marker id={arrow} markerWidth="7" markerHeight="8" refX="7" refY="4" markerUnits="userSpaceOnUse">
                  <path d="M0 0L7 4L0 8Z" fill="var(--text-secondary)" />
                </marker>
              </defs>
              {edges.map(({ from, to, path }) => (
                <path key={`${from}-${to}`} d={path} className={`goal-dag-edge ${edgeClass(from, to)} ${searchEdgeClass(from, to)}`}
                  markerEnd={`url(#${arrow})`} />
              ))}
            </svg>
            {order.map((i) => {
              const node = nodes[i];
              const status = statuses[i];
              const Icon = statusIcons[status];
              const text = t.goals.taskStatuses[status];
              const detail = blockerLabel(blockers[i]);
              const title = [
                `[${node.key}] ${node.task.title}`, text,
                node.task.assignee_peer && `@${node.task.assignee_peer}`,
                node.task.blocked_by.length && `${t.goals.blockedByLabel} (blocked_by): ${node.task.blocked_by.join(", ")}`,
                node.task.lock_key && `${t.goals.lockLabel} (lock_key): ${node.task.lock_key}`,
                node.task.verify_cmd && `${resolvedLocale.startsWith("zh") ? "验证命令" : "Verify"} (verify_cmd): ${node.task.verify_cmd}`,
                node.task.attempt > 0 && `${t.goals.attemptLabel}: ${node.task.attempt}`,
                node.task.retry_count > 0 && `${t.goals.retryLabel}: ${node.task.retry_count}`,
                node.task.lease_expires_at && `${t.goals.leaseLabel}: ${formatDateTime(node.task.lease_expires_at, resolvedLocale)}`,
                detail,
                ...[...node.issues].map((issue) => labels[issue]),
              ].filter(Boolean).join(" · ");
              return (
                <button key={node.id} type="button" data-status={status}
                  data-node-index={i} tabIndex={node.id === tabStop ? 0 : -1}
                  onKeyDown={guardActivation}
                  ref={(el) => {
                    if (el) buttons.current.set(node.id, el);
                    else buttons.current.delete(node.id);
                  }}
                  className={`goal-dag-node ${nodeClass(i)} ${searchClass(i)}`}
                  style={{ left: node.x, top: node.y, width: NODE_WIDTH, height: NODE_HEIGHT }}
                  aria-pressed={node.id === selectedId} aria-label={title} title={title}
                  onMouseEnter={() => setHover(node.id)}
                  onMouseLeave={() => setHover(null)}
                  onFocus={() => { setHover(null); setFocus(node.id); }}
                  onBlur={() => setFocus(null)}
                  onClick={(event) => {
                    if (scale < 0.65) return locate(node.id);
                    // WebKit doesn't always focus a clicked button.
                    event.currentTarget.focus({ preventScroll: true });
                    setHover(null);
                    setFocus(node.id);
                    onSelect(node.id);
                  }}
                >
                  <span className="goal-dag-key">
                    <span className="mono">{node.key}</span>
                    {node.issues.size > 0 && <TriangleAlert size={13} />}
                  </span>
                  <strong>{node.task.title || node.key}</strong>
                  <span className="goal-dag-status"><Icon size={13} />{text}</span>
                </button>
              );
            })}
          </div>
        </div>
      </div>
      <div className="goal-dag-navigation">
        <GoalDagMinimap graph={graph} statuses={statuses} selectedId={selectedId} viewport={viewport} scale={scale} />
        <div className="goal-dag-footer">
          {trace ? (
            <>
              <span className="upstream"><ArrowRight size={13} />{labels.upstream} {trace.upstream.size}</span>
              <span className="downstream"><ArrowRight size={13} />{labels.downstream} {trace.downstream.size}</span>
            </>
          ) : <span>{labels.hint}</span>}
          {activeBlocker && (
            <span className="goal-dag-blocker" title={blockerLabel(activeBlocker)}>
              <TriangleAlert size={13} />{blockerLabel(activeBlocker)}
              {activeBlocker.nodes.length > 0 && (
                <button type="button" className="btn btn-sm"
                  title={labels.locateBlocker}
                  onClick={() => locate(nodes[activeBlocker.nodes[0]].id)}>
                  {labels.locateBlocker}
                </button>
              )}
            </span>
          )}
          {selected && (
            <button type="button" className="btn btn-sm"
              onClick={() => expanded ? changeView(selected.id) : onOpenTask(selected.id)}>
              <span className="mono">{selected.key}</span>{labels.details}<ArrowDown size={12} />
            </button>
          )}
        </div>
      </div>
    </section>
  );

  if (!expanded) return panel;
  return (
    <>
      <div aria-hidden="true" style={{ height: placeholder.current }} />
      <dialog ref={dialog} className="goal-dag-workspace" aria-modal="true" aria-labelledby={heading}
        onCancel={event => {
        if (event.defaultPrevented) return;
        event.preventDefault();
        event.stopPropagation();
        if (query) clearSearch();
        else changeView();
      }}>
        {panel}
      </dialog>
    </>
  );
}
