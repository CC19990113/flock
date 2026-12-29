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
  LockKeyhole,
  Maximize,
  MessageCircleQuestion,
  Minus,
  Pause,
  Plus,
  Search,
  ShieldCheck,
  Shrink,
  Sparkles,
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
  type DagStatus,
  type GoalDag,
} from "../goalDag";
import { formatCounts } from "../formatCounts";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { cn } from "../lib/utils";
import { usePreferences } from "../PreferencesContext";
import type { GoalStatus } from "../types";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { guardActivation, ignoreKey } from "./ui/keyboard";
import { GoalDagMinimap } from "./GoalDagMinimap";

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

const statusBarClass: Record<DagStatus, string> = {
  pending: "border-l-muted-foreground/50",
  blocked: "border-l-muted-foreground/60",
  locked: "border-l-teal-500",
  paused: "border-l-muted-foreground/50",
  approval: "border-l-amber-500",
  running: "border-l-primary",
  needs_input: "border-l-amber-500",
  needs_review: "border-l-violet-500",
  failed: "border-l-destructive",
  cancelled: "border-l-muted-foreground/40 border-dashed",
  done: "border-l-emerald-500",
  unknown: "border-l-muted-foreground/50",
};

const statusIconClass: Record<DagStatus, string> = {
  pending: "text-muted-foreground",
  blocked: "text-muted-foreground",
  locked: "text-teal-600 dark:text-teal-400",
  paused: "text-muted-foreground",
  approval: "text-amber-600 dark:text-amber-400",
  running: "text-primary",
  needs_input: "text-amber-600 dark:text-amber-400",
  needs_review: "text-violet-600 dark:text-violet-400",
  failed: "text-destructive",
  cancelled: "text-muted-foreground",
  done: "text-emerald-600 dark:text-emerald-400",
  unknown: "text-muted-foreground",
};

const statusTintClass: Partial<Record<DagStatus, string>> = {
  approval: "bg-amber-500/[0.06] ring-1 ring-amber-500/45",
  needs_input: "bg-amber-500/[0.06] ring-1 ring-amber-500/45",
  needs_review: "bg-violet-500/[0.07] ring-1 ring-violet-500/45",
  failed: "bg-destructive/[0.06] ring-1 ring-destructive/45",
  running: "bg-primary/[0.06]",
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
      <div className="flex flex-col items-center gap-2 rounded-xl bg-secondary/45 px-4 py-6 text-center text-sm text-muted-foreground">
        <span>{t.goals.dag.empty}</span>
        <a
          href={goalDagDocsUrl(resolvedLocale)}
          target="_blank"
          rel="noopener noreferrer"
          onClick={handleExternalLinkClick}
          className="inline-flex items-center gap-1 rounded-full bg-card px-2.5 py-1 text-xs font-medium text-primary shadow-xs ring-1 ring-border transition-colors hover:bg-primary/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <BookOpen className="size-3" aria-hidden="true" />
          <span>{resolvedLocale.startsWith("zh") ? "Goal DAG 文档" : "Goal DAG Docs"}</span>
        </a>
      </div>
    );
  }
  return <GoalDagPanel key={props.goalId} {...props} />;
}

function GoalDagPanel({
  ref,
  goalTitle,
  goalStatus,
  graph,
  selectedId,
  onSelect,
  onOpenTask,
}: GoalDagProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.goals.dag;
  const { nodes, order, edges, width, height } = graph;
  const { statuses, groups, visible } = useMemo(
    () => summarizeDag(graph, goalStatus),
    [graph, goalStatus]
  );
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
        if (
          x * scale >= el.scrollLeft &&
          x * scale <= el.scrollLeft + el.clientWidth &&
          y * scale >= el.scrollTop &&
          y * scale <= el.scrollTop + el.clientHeight
        ) {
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
    if (modal && !modal.contains(document.activeElement)) {
      toggle.current?.focus({ preventScroll: true });
    }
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
      case "failed":
        return fmt(labels.blockedByFailed, { tasks: taskNames });
      case "cancelled":
        return fmt(labels.blockedByCancelled, { tasks: taskNames });
      case "dependency":
        return fmt(labels.blockedByDependency, { tasks: taskNames });
      case "locked":
        return fmt(labels.blockedByLock, { holder: blocker.lockHolder ?? "?" });
      case "invalid":
        return labels.blockedByInvalid;
    }
  }

  function edgeStroke(from: number, to: number) {
    if (!trace) return "var(--muted-foreground)";
    if (to === active || trace.upstream.has(to)) return "var(--primary)";
    if (from === active || trace.downstream.has(from)) return "var(--purple, #8b5cf6)";
    return "var(--muted-foreground)";
  }

  function edgeOpacity(from: number, to: number) {
    const searchDim = searchNeedle && !(matchSet.has(from) || matchSet.has(to));
    if (trace) {
      if (to === active || from === active) return searchDim ? 0.25 : 1;
      if (trace.upstream.has(to) || trace.downstream.has(from)) return searchDim ? 0.2 : 0.78;
      return 0.12;
    }
    return searchDim ? 0.12 : 0.62;
  }

  function edgeWidth(from: number, to: number) {
    if (trace && (to === active || from === active)) return 2.5;
    return 1.5;
  }

  function nodeRelation(i: number): "active" | "upstream-direct" | "upstream" | "downstream-direct" | "downstream" | "dim" | "none" {
    if (!trace) return "none";
    if (active === i) return "active";
    if (trace.upstream.has(i)) return nodes[active].parents.includes(i) ? "upstream-direct" : "upstream";
    if (trace.downstream.has(i)) return nodes[active].children.includes(i) ? "downstream-direct" : "downstream";
    return "dim";
  }

  const panel = (
    <section
      className={cn(
        "goal-dag overflow-hidden rounded-xl border border-border bg-background/60 text-xs text-foreground",
        expanded && "flex h-full flex-col overflow-auto overscroll-contain rounded-none border-0 bg-card"
      )}
      aria-labelledby={expanded ? undefined : heading}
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
          const focused = nodes.find((node) => buttons.current.get(node.id) === document.activeElement);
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
      {/* Top Toolbar */}
      <div
        className={cn(
          "flex flex-wrap items-center gap-2 px-3 py-2",
          expanded && "sticky top-0 z-10 border-b border-border bg-sidebar/90 backdrop-blur-md"
        )}
      >
        <h3
          id={heading}
          className="m-0 flex min-w-0 items-center gap-1.5 whitespace-nowrap text-sm font-semibold tracking-tight text-foreground"
        >
          <Workflow className="size-3.5 shrink-0 text-primary" aria-hidden="true" />
          <span>{labels.heading}</span>
          {expanded && (
            <span
              className="ml-1 max-w-[36vw] truncate border-l border-border pl-2.5 font-medium text-muted-foreground"
              title={goalTitle}
            >
              {goalTitle}
            </span>
          )}
        </h3>
        <span className="whitespace-nowrap tabular-nums text-muted-foreground">{progress}</span>
        {!expanded && (
          <a
            href={goalDagDocsUrl(resolvedLocale)}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
            title={
              resolvedLocale.startsWith("zh")
                ? "查看 Goal DAG 字段与审批门禁文档"
                : "Open Goal DAG & approval gate docs"
            }
            className="inline-flex items-center gap-1 rounded-full bg-secondary/75 px-2.5 py-0.5 text-[11px] font-medium text-primary transition-colors hover:bg-primary/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <BookOpen className="size-3" aria-hidden="true" />
            <span>{resolvedLocale.startsWith("zh") ? "文档" : "Docs"}</span>
          </a>
        )}
        <div className="ml-auto flex min-w-0 flex-wrap items-center gap-1">
          <Button
            variant="ghost"
            size="icon-xs"
            className="size-6.5 rounded-full text-muted-foreground hover:text-foreground"
            title={labels.zoomOut}
            aria-label={labels.zoomOut}
            disabled={scale <= Math.min(0.3, fit)}
            onClick={() => setZoom(Math.max(Math.min(0.3, fit), scale - 0.2))}
          >
            <Minus className="size-3.5" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="h-6.5 min-w-12 rounded-full px-2 text-xs tabular-nums text-muted-foreground hover:text-foreground"
            title={labels.reset}
            aria-label={labels.reset}
            onClick={() => setZoom(1)}
          >
            {scale < 0.005 ? "<1" : Math.round(scale * 100)}%
          </Button>
          <Button
            variant="ghost"
            size="icon-xs"
            className="size-6.5 rounded-full text-muted-foreground hover:text-foreground"
            title={labels.zoomIn}
            aria-label={labels.zoomIn}
            disabled={scale >= 2}
            onClick={() => setZoom(Math.min(2, scale + 0.2))}
          >
            <Plus className="size-3.5" />
          </Button>
          <Button
            variant="ghost"
            size="icon-xs"
            className="size-6.5 rounded-full text-muted-foreground hover:text-foreground"
            title={labels.fit}
            aria-label={labels.fit}
            onClick={() => setZoom("fit")}
          >
            <Maximize className="size-3.5" />
          </Button>
          <Button
            ref={toggle}
            variant="secondary"
            size="sm"
            className="goal-dag-toggle ml-1 h-6.5 rounded-full px-2.5 text-xs font-medium"
            aria-haspopup={expanded ? undefined : "dialog"}
            title={expanded ? labels.collapse : labels.expand}
            onClick={() => changeView()}
          >
            {expanded ? <Shrink className="size-3.5" /> : <Expand className="size-3.5" />}
            <span>{expanded ? labels.collapse : labels.expand}</span>
          </Button>
        </div>
      </div>

      {/* Search Strip */}
      <div
        role="search"
        aria-label={labels.search}
        className="flex min-w-0 flex-wrap items-center gap-1.5 border-t border-border px-2.5 py-1.5 text-muted-foreground"
      >
        <Search className="size-3.5 shrink-0" aria-hidden="true" />
        <Input
          ref={searchInput}
          type="search"
          value={query}
          placeholder={labels.searchPlaceholder}
          aria-label={labels.search}
          className="h-7 min-w-20 flex-1 rounded-lg bg-card/80 px-2.5 text-xs shadow-none [&::-webkit-search-cancel-button]:hidden"
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !ignoreKey(event) && !event.repeat) {
              event.preventDefault();
              cycle(matches, true);
            }
          }}
        />
        <span className="whitespace-nowrap tabular-nums text-[11px]" aria-live="polite">
          {searchNeedle
            ? formatCounts(labels.searchCount, { matches: matches.length, total: nodes.length })
            : formatCounts(labels.searchAll, { total: nodes.length })}
        </span>
        <span className="sr-only" role="status">
          {selected &&
            currentMatch >= 0 &&
            `${currentMatch + 1}/${matches.length} · [${selected.key}] ${selected.task.title}`}
        </span>
        {query && (
          <Button
            variant="ghost"
            size="icon-xs"
            className="size-6.5 rounded-md text-muted-foreground hover:text-foreground"
            title={labels.clearSearch}
            aria-label={labels.clearSearch}
            onClick={clearSearch}
          >
            <X className="size-3.5" />
          </Button>
        )}
        <Button
          variant="ghost"
          size="icon-xs"
          className="size-6.5 rounded-md text-muted-foreground hover:text-foreground"
          title={labels.nextMatch}
          aria-label={labels.nextMatch}
          disabled={!matches.length}
          onClick={() => cycle(matches)}
        >
          <ChevronRight className="size-3.5" />
        </Button>
      </div>

      {/* Progress Track */}
      <div
        role="progressbar"
        aria-label={progress}
        aria-valuemin={0}
        aria-valuenow={groups.done.length}
        aria-valuemax={nodes.length}
        aria-valuetext={progress}
        className="h-1 bg-secondary"
      >
        <div
          className="h-full bg-emerald-500 transition-[width] duration-200"
          style={{ width: `${(100 * groups.done.length) / nodes.length}%` }}
        />
      </div>

      {/* Status Distribution Chips */}
      <div
        role="group"
        aria-label={labels.distribution}
        className="flex flex-wrap gap-1.5 border-b border-border px-2.5 py-1.5"
      >
        {visible.map((status) => {
          const targets = groups[status];
          const text = t.goals.taskStatuses[status];
          const label = fmt(labels.nextStatus, { status: text, count: targets.length });
          const Icon = statusIcons[status];
          return (
            <button
              key={status}
              type="button"
              data-status={status}
              title={label}
              aria-label={label}
              onClick={() => cycle(targets)}
              className="inline-flex min-h-6 cursor-pointer items-center gap-1 whitespace-nowrap rounded-full bg-secondary/75 px-2.5 py-0.5 text-[11px] font-medium text-muted-foreground transition-colors hover:bg-primary/12 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <Icon className={cn("size-3", statusIconClass[status])} aria-hidden="true" />
              <span>{text}</span>
              <strong className="tabular-nums text-foreground">{targets.length}</strong>
            </button>
          );
        })}
      </div>

      {/* Graph Integrity Issues */}
      {issues.length > 0 && (
        <details
          className={cn(
            "bg-amber-500/10 px-3 py-1.5 text-xs text-foreground",
            expanded && "max-h-[22vh] overflow-auto"
          )}
        >
          <summary className="cursor-pointer font-semibold text-amber-800 dark:text-amber-300">
            {fmt(labels.issues, { count: issues.length })}
          </summary>
          <div className="mt-1 space-y-0.5">
            {issues.map((node) => (
              <div key={node.id}>
                <strong>{node.key}</strong> ·{" "}
                {[...node.issues].map((issue) => labels[issue]).join(" · ")}
                {node.unresolved.length > 0 && ` (${node.unresolved.join(", ")})`}
              </div>
            ))}
          </div>
        </details>
      )}

      {/* Interactive Pan/Zoom Canvas */}
      <div
        ref={viewport}
        role="region"
        tabIndex={0}
        aria-label={labels.canvas}
        style={expanded ? undefined : { height: height + 16 }}
        className={cn(
          "flex cursor-grab select-none overflow-auto border-y border-border bg-background bg-[radial-gradient(var(--border-strong)_0.8px,transparent_1px)] bg-[length:16px_16px] bg-center active:cursor-grabbing focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-ring",
          expanded ? "min-h-32 flex-1" : "max-h-[clamp(230px,40vh,440px)]"
        )}
        onScroll={(event) => rememberCenter(event.currentTarget)}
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
          drag.current = {
            id: event.pointerId,
            x: el.scrollLeft + event.clientX,
            y: el.scrollTop + event.clientY,
          };
        }}
        onPointerMove={(event) => {
          const start = drag.current;
          if (start?.id !== event.pointerId) return;
          event.currentTarget.scrollLeft = start.x - event.clientX;
          event.currentTarget.scrollTop = start.y - event.clientY;
        }}
        onLostPointerCapture={() => {
          drag.current = null;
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
                <marker
                  id={arrow}
                  markerWidth="7"
                  markerHeight="8"
                  refX="7"
                  refY="4"
                  markerUnits="userSpaceOnUse"
                >
                  <path d="M0 0L7 4L0 8Z" fill="var(--muted-foreground)" />
                </marker>
              </defs>
              {edges.map(({ from, to, path }) => (
                <path
                  key={`${from}-${to}`}
                  d={path}
                  fill="none"
                  stroke={edgeStroke(from, to)}
                  strokeWidth={edgeWidth(from, to)}
                  strokeLinecap="round"
                  opacity={edgeOpacity(from, to)}
                  markerEnd={`url(#${arrow})`}
                  className="transition-[opacity,stroke-width] duration-150"
                />
              ))}
            </svg>
            {order.map((i) => {
              const node = nodes[i];
              const status = statuses[i];
              const Icon = statusIcons[status];
              const text = t.goals.taskStatuses[status];
              const detail = blockerLabel(blockers[i]);
              const relation = nodeRelation(i);
              const isSelected = node.id === selectedId;
              const isSearchHit = Boolean(searchNeedle) && matchSet.has(i);
              const isSearchDim = Boolean(searchNeedle) && !matchSet.has(i);
              const title = [
                `[${node.key}] ${node.task.title}`,
                text,
                node.task.assignee_peer && `@${node.task.assignee_peer}`,
                node.task.model && `model: ${node.task.model}`,
                node.task.blocked_by.length &&
                  `${t.goals.blockedByLabel} (blocked_by): ${node.task.blocked_by.join(", ")}`,
                node.task.lock_key && `${t.goals.lockLabel} (lock_key): ${node.task.lock_key}`,
                node.task.verify_cmd &&
                  `${resolvedLocale.startsWith("zh") ? "验证命令" : "Verify"} (verify_cmd): ${node.task.verify_cmd}`,
                node.task.attempt > 0 && `${t.goals.attemptLabel}: ${node.task.attempt}`,
                node.task.retry_count > 0 && `${t.goals.retryLabel}: ${node.task.retry_count}`,
                node.task.lease_expires_at &&
                  `${t.goals.leaseLabel}: ${formatDateTime(node.task.lease_expires_at, resolvedLocale)}`,
                detail,
                ...[...node.issues].map((issue) => labels[issue]),
              ]
                .filter(Boolean)
                .join(" · ");
              return (
                <button
                  key={node.id}
                  type="button"
                  data-status={status}
                  data-node-index={i}
                  tabIndex={node.id === tabStop ? 0 : -1}
                  onKeyDown={guardActivation}
                  ref={(el) => {
                    if (el) buttons.current.set(node.id, el);
                    else buttons.current.delete(node.id);
                  }}
                  style={{ left: node.x, top: node.y, width: NODE_WIDTH, height: NODE_HEIGHT }}
                  aria-pressed={isSelected}
                  aria-label={title}
                  title={title}
                  onMouseEnter={() => setHover(node.id)}
                  onMouseLeave={() => setHover(null)}
                  onFocus={() => {
                    setHover(null);
                    setFocus(node.id);
                  }}
                  onBlur={() => setFocus(null)}
                  onClick={(event) => {
                    if (scale < 0.65) return locate(node.id);
                    // WebKit doesn't always focus a clicked button.
                    event.currentTarget.focus({ preventScroll: true });
                    setHover(null);
                    setFocus(node.id);
                    onSelect(node.id);
                  }}
                  className={cn(
                    "goal-dag-node absolute flex cursor-pointer flex-col justify-between rounded-xl border-l-[3px] bg-card px-2.5 py-2 text-left leading-snug text-foreground shadow-xs transition-[box-shadow,background-color,opacity] duration-150 hover:shadow-md focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
                    statusBarClass[status],
                    statusTintClass[status],
                    relation === "dim" && "opacity-50",
                    isSearchDim && relation !== "active" && !isSelected && "opacity-35",
                    relation === "upstream" && "outline-1 outline-dashed outline-primary/70 outline-offset-1",
                    relation === "upstream-direct" && "outline-2 outline-primary",
                    relation === "downstream" && "outline-1 outline-dashed outline-violet-500/70 outline-offset-1",
                    relation === "downstream-direct" && "outline-2 outline-violet-500",
                    (relation === "active" || isSelected) && "outline-2 outline-offset-2 outline-ring shadow-md",
                    isSearchHit && "opacity-100 outline-2 outline-offset-2 outline-ring"
                  )}
                >
                  <span className="flex items-center justify-between gap-1 text-[11px] text-muted-foreground">
                    <span className="truncate font-mono">{node.key}</span>
                    <span className="flex shrink-0 items-center gap-1">
                      {node.task.model && (
                        <span
                          className="inline-flex max-w-[74px] items-center gap-0.5 truncate rounded bg-violet-500/12 px-1 py-px font-mono text-[10px] text-violet-700 dark:text-violet-300"
                          title={node.task.model}
                        >
                          <Sparkles className="size-2.5 shrink-0" aria-hidden="true" />
                          <span className="truncate">{node.task.model}</span>
                        </span>
                      )}
                      {node.issues.size > 0 && (
                        <TriangleAlert
                          className="size-3 shrink-0 text-amber-600 dark:text-amber-400"
                          aria-hidden="true"
                        />
                      )}
                    </span>
                  </span>
                  <strong className="truncate text-[13px] font-semibold text-foreground">
                    {node.task.title || node.key}
                  </strong>
                  <span className="flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground">
                    <Icon className={cn("size-3 shrink-0", statusIconClass[status])} aria-hidden="true" />
                    <span className="truncate">{text}</span>
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      </div>

      {/* Minimap & Trace Footer */}
      <div className="flex flex-wrap items-center">
        <GoalDagMinimap
          graph={graph}
          statuses={statuses}
          selectedId={selectedId}
          viewport={viewport}
          scale={scale}
        />
        <div className="flex min-h-10 min-w-0 flex-[1_1_300px] flex-wrap items-center gap-2 px-3 py-2 text-muted-foreground">
          {trace ? (
            <>
              <span className="inline-flex items-center gap-1 text-primary">
                <ArrowRight className="size-3" aria-hidden="true" />
                {labels.upstream} {trace.upstream.size}
              </span>
              <span className="inline-flex items-center gap-1 text-violet-600 dark:text-violet-400">
                <ArrowRight className="size-3" aria-hidden="true" />
                {labels.downstream} {trace.downstream.size}
              </span>
            </>
          ) : (
            <span>{labels.hint}</span>
          )}
          {activeBlocker && (
            <span
              className="inline-flex min-w-0 items-center gap-1.5 rounded-full bg-amber-500/12 px-2.5 py-0.5 text-[11px] font-medium text-amber-800 dark:text-amber-300"
              title={blockerLabel(activeBlocker)}
            >
              <TriangleAlert className="size-3 shrink-0" aria-hidden="true" />
              <span className="truncate">{blockerLabel(activeBlocker)}</span>
              {activeBlocker.nodes.length > 0 && (
                <Button
                  variant="ghost"
                  size="sm"
                  className="ml-0.5 h-5 rounded-full px-1.5 text-[11px] text-amber-900 hover:bg-amber-500/20 dark:text-amber-200"
                  title={labels.locateBlocker}
                  onClick={() => locate(nodes[activeBlocker.nodes[0]].id)}
                >
                  {labels.locateBlocker}
                </Button>
              )}
            </span>
          )}
          {selected && (
            <Button
              variant="secondary"
              size="sm"
              className="ml-auto h-7 rounded-full px-2.5 text-xs"
              onClick={() => (expanded ? changeView(selected.id) : onOpenTask(selected.id))}
            >
              <span className="max-w-[9em] truncate font-mono">{selected.key}</span>
              <span>{labels.details}</span>
              <ArrowDown className="size-3" aria-hidden="true" />
            </Button>
          )}
        </div>
      </div>
    </section>
  );

  if (!expanded) return panel;
  return (
    <>
      <div aria-hidden="true" style={{ height: placeholder.current }} />
      <dialog
        ref={dialog}
        aria-modal="true"
        aria-labelledby={heading}
        className="fixed inset-0 m-auto h-[calc(100%-clamp(12px,3vmin,40px))] w-[calc(100%-clamp(12px,3vmin,40px))] max-h-none max-w-none overflow-hidden rounded-xl border border-border bg-card p-0 text-foreground shadow-2xl backdrop:bg-black/55 backdrop:backdrop-blur-md"
        onCancel={(event) => {
          if (event.defaultPrevented) return;
          event.preventDefault();
          event.stopPropagation();
          if (query) clearSearch();
          else changeView();
        }}
      >
        {panel}
      </dialog>
    </>
  );
}
