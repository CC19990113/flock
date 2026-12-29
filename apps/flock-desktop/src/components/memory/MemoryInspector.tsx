import React, { useId, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  Crosshair,
  FileCode2,
  FolderGit2,
  GitBranch,
  Layers,
  RefreshCw,
  Send,
  ShieldCheck,
  Terminal,
  X,
} from "lucide-react";
import { formatDateTime } from "../../api";
import { memoryError } from "./memoryMessages";
import { formatCounts } from "../../formatCounts";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ignoreKey } from "../ui/keyboard";
import { UiTooltip } from "../ui/Tooltip";
import { cn } from "@/lib/utils";
import type {
  SessionGraphSessionResponse,
  SessionGraphTouchedFile,
  SessionGraphTraceNode,
  SessionGraphTraceResponse,
} from "../../types";
import {
  decodeInspectorEvent,
  decodeInspectorSessionResponse,
  isInspectorAnchorMismatch,
  previewRawEvent,
} from "./inspectorDecoder";
import { MarkdownLite } from "./MarkdownLite";
import {
  BUDGET_OPTIONS,
  buildContextMarkdown,
  countTraceDescendants,
  entryKindBadgeClass,
  extractHighlightTerms,
  isRealFilePath,
  shortBaseName,
  sourceBadgeClass,
  WINDOW_TURN_OPTIONS,
  type ExpandedEventState,
  type InspectorTab,
  type SelectedTarget,
  type ShareMemoryPayload,
} from "./memoryUtils";

const MAX_BUDGET = 200_000;
function boundedBudget(value: number) {
  return Number.isSafeInteger(value) && value > 0 && value <= MAX_BUDGET ? value : MAX_BUDGET;
}

const budgets = BUDGET_OPTIONS.map(option =>
  option.value === 0 ? { value: MAX_BUDGET, label: "200K" } : option
);
const tabs: InspectorTab[] = ["context", "files", "lineage"];

interface MemoryInspectorProps {
  reducedMotion?: boolean;
  settingsMismatch?: boolean;
  online: boolean;
  selected: SelectedTarget;
  activeQuery: string;
  inspectorTab: InspectorTab;
  windowTurns: number;
  budgetChars: number;
  inspectorFoldTools: boolean;
  inspectorLoading: boolean;
  inspectorLoadingMore: boolean;
  inspectorLoadingEarlier: boolean;
  inspectorError: string | null;
  tabError?: string | null;
  inspectorData: SessionGraphSessionResponse | null;
  expandedEvents: Record<string, ExpandedEventState>;
  sessionFiles: SessionGraphTouchedFile[] | null;
  sessionFilesLoading: boolean;
  sessionTrace: SessionGraphTraceResponse | null;
  sessionTraceLoading: boolean;
  copiedKey: string | null;
  inspectorScrollRef: React.RefObject<HTMLDivElement | null>;
  onTabChange: (tab: InspectorTab) => void;
  onClose: () => void;
  onRefetch: (opts?: { foldTools?: boolean; turns?: number; maxChars?: number }) => void;
  onLoadEarlier: () => void;
  onLoadMore: () => void;
  onJumpToAnchor: () => void;
  onToggleRawEvent: (entryKey: string, eventSeq: number, forceRetry?: boolean) => void;
  onCopyText: (key: string, value: string) => void;
  onTraceFile: (filePath: string) => void;
  onSelectSessionById: (
    sessionId: string,
    source?: string,
    title?: string,
    workspace?: string,
    node?: string
  ) => void;
  onShareMemory: (payload: ShareMemoryPayload) => void;
  sourceLabel: (src: string) => string;
  entryKindLabel: (kind: string) => string;
}

function RawEventDetail({
  state,
  seq,
  online,
  blocked,
  copied,
  onRetry,
  onCopy,
}: {
  state: ExpandedEventState;
  seq: number;
  online: boolean;
  blocked: boolean;
  copied: boolean;
  onRetry: () => void;
  onCopy: (text: string) => void;
}) {
  const { t, resolvedLocale } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const [expandedEvent, setExpandedEvent] = useState<ExpandedEventState["event"]>(null);
  const expanded = expandedEvent !== null && state.event === expandedEvent;
  const raw = useMemo(() => {
    if (state.loading || state.error) return null;
    const result = decodeInspectorEvent(state.event, seq);
    if (!result.ok) return result;
    const preview = previewRawEvent(result.data);
    return preview.ok ? { ...preview, type: result.data.type } : preview;
  }, [seq, state.loading, state.error, state.event]);

  if (state.loading) {
    return (
      <div className="flex items-center gap-2 py-2 text-xs text-muted-foreground" role="status" aria-live="polite">
        <RefreshCw size={12} className="animate-spin" />
        <span>{t.sessiongraph.loadingEvent}</span>
      </div>
    );
  }
  if (!raw?.ok) {
    return (
      <div
        className="gm-inspector-error flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
        role="alert"
      >
        <span>{memoryError(state.error || raw?.error, resolvedLocale)}</span>
        <Button type="button" variant="outline" size="sm" disabled={!online || blocked} onClick={onRetry} className="h-7 px-2 text-xs">
          <RefreshCw size={12} />
          <span>{t.app.retry}</span>
        </Button>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2 font-mono text-[11px] text-muted-foreground">
        <span>{`${raw.type} · seq #${seq}`}</span>
        <button
          type="button"
          className={cn(
            "inline-flex h-6 cursor-pointer items-center gap-1 rounded-md px-1.5 font-mono text-[11px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
            copied
              ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
              : "bg-secondary text-muted-foreground hover:text-foreground"
          )}
          disabled={blocked}
          onClick={() => onCopy(raw.full)}
        >
          {copied ? <Check size={11} /> : <Copy size={11} />}
          <span>{copied ? t.sessiongraph.copiedBadge : t.sessiongraph.copyRawBtn}</span>
        </button>
      </div>
      {raw.truncated && (
        <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground">
          <span>{zh ? `共 ${raw.totalChars} 个字符` : `${raw.totalChars} characters total`}</span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-expanded={expanded}
            onClick={() => setExpandedEvent(expanded ? null : state.event)}
            className="h-6 px-2 text-[11px]"
          >
            {expanded ? (zh ? "收起" : "Collapse") : (zh ? "展开全文" : "Show full event")}
          </Button>
        </div>
      )}
      <pre className="gm-raw-pre m-0 max-h-80 overflow-auto rounded-lg bg-background/80 p-2.5 font-mono text-[11px] leading-relaxed text-foreground whitespace-pre-wrap break-all">
        {expanded ? raw.full : raw.preview}
      </pre>
    </div>
  );
}

export const MemoryInspector: React.FC<MemoryInspectorProps> = ({
  online,
  selected,
  activeQuery,
  inspectorTab,
  windowTurns,
  budgetChars,
  inspectorFoldTools,
  inspectorLoading,
  inspectorLoadingMore,
  inspectorLoadingEarlier,
  inspectorError,
  tabError,
  inspectorData: response,
  settingsMismatch,
  reducedMotion,
  expandedEvents,
  sessionFiles,
  sessionFilesLoading,
  sessionTrace,
  sessionTraceLoading,
  copiedKey,
  inspectorScrollRef,
  onTabChange,
  onClose,
  onRefetch,
  onLoadEarlier,
  onLoadMore,
  onJumpToAnchor,
  onToggleRawEvent,
  onCopyText,
  onTraceFile,
  onSelectSessionById,
  onShareMemory,
  sourceLabel,
  entryKindLabel,
}) => {
  const { t, resolvedLocale, reducedMotion: preferReducedMotion } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const id = useId();
  const decoded = useMemo(() => (response === null ? null : decodeInspectorSessionResponse(response)), [response]);
  const inspectorData = decoded?.ok ? decoded.data : null;
  const blocked = !!settingsMismatch || isInspectorAnchorMismatch(inspectorData, selected, inspectorLoading);
  const busy = inspectorLoading || inspectorLoadingEarlier || inspectorLoadingMore;
  const safeBudget = boundedBudget(budgetChars);
  const unsafeBudget = budgetChars !== safeBudget;
  const refetch = (opts?: { turns?: number; foldTools?: boolean; maxChars?: number }) =>
    onRefetch({ ...opts, maxChars: boundedBudget(opts?.maxChars ?? budgetChars) });

  let error = inspectorError;
  const occurrences = new Map<number, number>();
  if (decoded && !decoded.ok) {
    error = decoded.error;
  } else if (!inspectorLoading && !error && blocked) {
    error = inspectorData
      ? (zh ? "会话或锚点不匹配，复制和分享已停用。" : "Session or anchor mismatch. Copy and share disabled.")
      : (zh ? "未收到会话数据，请重试。" : "Missing session response. Please retry.");
  }

  const pageDisabled = !online || blocked || busy || unsafeBudget;
  const pageLock = useRef(false);
  const loadPage = async (load: () => void | Promise<void>) => {
    if (pageDisabled || pageLock.current) return;
    pageLock.current = true;
    try {
      await (load() ?? new Promise<void>(resolve => setTimeout(resolve, 0)));
    } finally {
      pageLock.current = false;
    }
  };

  const jumpToAnchor = () => {
    if (reducedMotion || preferReducedMotion) {
      inspectorScrollRef.current?.querySelector(".gm-msg.anchored")
        ?.scrollIntoView({ behavior: "auto", block: "center" });
    } else {
      onJumpToAnchor();
    }
  };

  const handleEscape = (event: React.KeyboardEvent) => {
    if (event.key !== "Escape" || event.repeat || ignoreKey(event)) return;
    event.preventDefault();
    event.stopPropagation();
    onClose();
  };

  const tabProps = (tab: InspectorTab) => ({
    id: `${id}-tab-${tab}`,
    "aria-controls": `${id}-panel-${tab}`,
    "aria-selected": inspectorTab === tab,
    tabIndex: inspectorTab === tab ? 0 : -1,
    onClick: () => onTabChange(tab),
    onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (ignoreKey(event) || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
      const index = tabs.indexOf(tab);
      let next: InspectorTab;
      switch (event.key) {
        case "Home": next = tabs[0]; break;
        case "End": next = tabs[tabs.length - 1]; break;
        case "ArrowLeft": next = tabs[(index + tabs.length - 1) % tabs.length]; break;
        case "ArrowRight": next = tabs[(index + 1) % tabs.length]; break;
        default: return;
      }
      event.preventDefault();
      event.stopPropagation();
      event.currentTarget.ownerDocument.getElementById(`${id}-tab-${next}`)?.focus();
      onTabChange(next);
    },
  });

  const highlightTerms = useMemo(() => extractHighlightTerms(activeQuery), [activeQuery]);

  const visibleSessionFiles = useMemo(
    () => (sessionFiles ?? []).filter((f) => isRealFilePath(f.path)),
    [sessionFiles]
  );

  const foldedCount = useMemo(() => {
    if (!inspectorData) return 0;
    return inspectorData.entries.filter((e) => e.folded).length;
  }, [inspectorData]);

  const lineageCount = useMemo(() => {
    if (!sessionTrace) return 0;
    const anc = sessionTrace.ancestors?.length ?? 0;
    const desc = countTraceDescendants(sessionTrace.descendants);
    return anc + desc;
  }, [sessionTrace]);

  const budgetRatio = useMemo(() => {
    if (!inspectorData || inspectorData.budgetChars <= 0) return 0;
    return Math.min(1, inspectorData.usedChars / inspectorData.budgetChars);
  }, [inspectorData]);

  const budgetFillClass =
    inspectorData?.truncated || budgetRatio >= 0.9
      ? "bg-destructive"
      : budgetRatio >= 0.7
        ? "bg-amber-500"
        : "bg-emerald-500";

  const tabClass = (active: boolean) =>
    cn(
      "inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md px-2.5 text-xs font-medium whitespace-nowrap transition-all outline-none",
      "focus-visible:ring-2 focus-visible:ring-ring",
      active ? "bg-card text-foreground shadow-xs" : "text-muted-foreground hover:text-foreground"
    );

  const miniSegBtn = (active: boolean) =>
    cn(
      "inline-flex h-6 cursor-pointer items-center rounded-md px-2 font-mono text-[10px] font-medium transition-all outline-none",
      "focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
      active ? "bg-card text-foreground shadow-xs" : "text-muted-foreground hover:text-foreground"
    );

  const renderTraceNodes = (nodes: SessionGraphTraceNode[], depth = 0): React.ReactNode =>
    nodes.map((node) => {
      const s = node.session;
      return (
        <div key={s.sessionId} className="flex flex-col gap-1.5" style={{ marginLeft: depth * 14 }}>
          <button
            type="button"
            className="gm-lineage-card flex cursor-pointer flex-col gap-1 rounded-xl bg-secondary/45 px-3 py-2.5 text-left transition-colors outline-none hover:bg-secondary/80 focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
            disabled={unsafeBudget}
            onClick={() =>
              onSelectSessionById(
                s.sessionId,
                s.source,
                s.title || t.sessiongraph.untitledSession,
                s.workspace,
                selected.node
              )
            }
          >
            <div className="flex items-start justify-between gap-2">
              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                <Badge className={cn("text-[10px]", sourceBadgeClass(s.source))}>
                  {sourceLabel(s.source)}
                </Badge>
                <span className="truncate text-xs font-semibold text-foreground">
                  {s.title || t.sessiongraph.untitledSession}
                </span>
              </div>
              <span className="shrink-0 font-mono text-[10px] text-muted-foreground tabular-nums">
                {formatDateTime(s.lastAt || s.createdAt, resolvedLocale)}
              </span>
            </div>
            <div className="flex flex-wrap gap-1.5 font-mono text-[10px] text-muted-foreground">
              <span>{s.sessionId.slice(0, 14)}</span>
              {s.workspace && <span>· {shortBaseName(s.workspace)}</span>}
              <span>
                ·{" "}
                {formatCounts(t.sessiongraph.recentSessionMeta, {
                  turns: s.turns,
                  entries: s.entries,
                })}
              </span>
            </div>
          </button>
          {node.descendants?.length > 0 && renderTraceNodes(node.descendants, depth + 1)}
        </div>
      );
    });

  const handleShareInspector = () => {
    if (blocked || !inspectorData) return;
    const { window, entries } = inspectorData;
    const start = window.startSeq ?? entries[0]?.seq ?? Math.max(0, selected.anchorStartSeq);
    const end = window.endSeq ?? entries.at(-1)?.seq ?? Math.max(0, selected.anchorEndSeq);
    const seqRange = `seq ${start}..${end}`;
    const digestPreview = entries
      .slice(0, 3)
      .map(e => `- **${entryKindLabel(e.kind)} (#${e.seq}):** ${e.text.slice(0, 200)}`)
      .join("\n");

    onShareMemory({
      title: selected.title,
      source: selected.source,
      sessionId: selected.sessionId,
      workspace: selected.workspace,
      seqRange,
      digestText: `**${selected.title}**\n${digestPreview}`,
      markdownText: buildContextMarkdown(selected, inspectorData),
    });
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex shrink-0 flex-col gap-2.5 border-b border-border px-4 py-3" onKeyDown={handleEscape}>
        <div className="flex items-center gap-2">
          <Button type="button" variant="ghost" size="sm" onClick={onClose} className="h-7 px-2 lg:hidden">
            <ArrowLeft size={13} />
            <span>{t.sessiongraph.inspectorBackBtn}</span>
          </Button>
          <Badge className={cn("shrink-0 text-[10px]", sourceBadgeClass(selected.source))} title={sourceLabel(selected.source)}>
            {sourceLabel(selected.source)}
          </Badge>
          <div className="min-w-0 flex-1 truncate text-sm font-semibold text-foreground" title={selected.title}>
            {selected.title}
          </div>
          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
            <Button
              type="button"
              variant="secondary"
              size="sm"
              className="gm-send-header-btn h-7 px-2.5 text-xs"
              aria-label={t.sessiongraph.sendToCollabBtn}
              disabled={blocked}
              onClick={event => {
                event.currentTarget.focus({ preventScroll: true });
                handleShareInspector();
              }}
            >
              <Send size={12} />
              <span className="hidden xl:inline">{t.sessiongraph.sendToCollabBtn}</span>
            </Button>
          </UiTooltip>
          <button
            type="button"
            className="gm-icon-close inline-flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            title={t.sessiongraph.inspectorCloseBtn}
            aria-label={t.sessiongraph.inspectorCloseBtn}
            onClick={onClose}
          >
            <X size={14} />
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
          <button
            type="button"
            className={cn(
              "inline-flex cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 font-mono transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
              copiedKey === `insp:${selected.sessionId}`
                ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                : "bg-secondary/70 text-muted-foreground hover:text-foreground"
            )}
            title={t.sessiongraph.copySessionTooltip}
            aria-label={t.sessiongraph.copySessionTooltip}
            disabled={blocked}
            onClick={() => onCopyText(`insp:${selected.sessionId}`, selected.sessionId)}
          >
            {copiedKey === `insp:${selected.sessionId}` ? <Check size={11} /> : <Copy size={11} />}
            <span className="max-w-[200px] truncate">{selected.sessionId}</span>
          </button>
          {selected.workspace && (
            <span className="inline-flex min-w-0 items-center gap-1 font-mono" title={selected.workspace}>
              <FolderGit2 size={11} className="shrink-0" />
              <span className="truncate">{selected.workspace}</span>
            </span>
          )}
        </div>

        {/* Inspector Sub-Tabs & Export Actions */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div
            className="inline-flex items-center gap-0.5 rounded-lg bg-secondary/70 p-1"
            role="tablist"
            aria-label={selected.title}
          >
            <button type="button" role="tab" {...tabProps("context")} className={tabClass(inspectorTab === "context")}>
              <Layers size={12} />
              <span>{t.sessiongraph.inspectorTabContext}</span>
            </button>
            <button type="button" role="tab" {...tabProps("files")} className={tabClass(inspectorTab === "files")}>
              <FileCode2 size={12} />
              <span>{t.sessiongraph.inspectorTabFiles}</span>
              {sessionFiles !== null && visibleSessionFiles.length > 0 && (
                <span className="rounded bg-background/80 px-1 font-mono text-[10px] text-muted-foreground">
                  {visibleSessionFiles.length}
                </span>
              )}
            </button>
            <button type="button" role="tab" {...tabProps("lineage")} className={tabClass(inspectorTab === "lineage")}>
              <GitBranch size={12} />
              <span>{t.sessiongraph.inspectorTabLineage}</span>
              {sessionTrace !== null && lineageCount > 0 && (
                <span className="rounded bg-background/80 px-1 font-mono text-[10px] text-muted-foreground">
                  {lineageCount}
                </span>
              )}
            </button>
          </div>

          {inspectorTab === "context" && inspectorData && (
            <div className="flex items-center gap-1.5">
              {selected.anchorStartSeq >= 0 && (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-xs"
                  title={t.sessiongraph.jumpToAnchorBtn}
                  aria-label={t.sessiongraph.jumpToAnchorBtn}
                  disabled={blocked}
                  onClick={jumpToAnchor}
                >
                  <Crosshair size={13} />
                </Button>
              )}
              <Button
                type="button"
                variant="outline"
                size="sm"
                className={cn(
                  "h-7 px-2 font-mono text-[11px]",
                  copiedKey === `md:${selected.sessionId}` &&
                    "border-emerald-500/40 bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"
                )}
                title={t.sessiongraph.copyMarkdownBtn}
                aria-label={t.sessiongraph.copyMarkdownBtn}
                disabled={blocked}
                onClick={() =>
                  onCopyText(`md:${selected.sessionId}`, buildContextMarkdown(selected, inspectorData))
                }
              >
                {copiedKey === `md:${selected.sessionId}` ? <Check size={12} /> : <Copy size={12} />}
                <span>
                  {copiedKey === `md:${selected.sessionId}` ? t.sessiongraph.copiedMarkdownBadge : "MD"}
                </span>
              </Button>
            </div>
          )}
        </div>

        {/* Safety Valve Control Bar (Context Tab) */}
        {inspectorTab === "context" && (
          <div className="flex flex-col gap-2 rounded-xl bg-secondary/40 p-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <span className="rounded-md bg-card px-2 py-0.5 font-mono text-[10px] font-medium text-foreground shadow-xs">
                  {fmt(t.sessiongraph.windowHeader, {
                    start:
                      inspectorData?.window?.startSeq ??
                      (inspectorData && inspectorData.entries.length > 0
                        ? inspectorData.entries[0].seq
                        : Math.max(0, selected.anchorStartSeq)),
                    end:
                      inspectorData?.window?.endSeq ??
                      (inspectorData && inspectorData.entries.length > 0
                        ? inspectorData.entries[inspectorData.entries.length - 1].seq
                        : Math.max(0, selected.anchorEndSeq)),
                  })}
                </span>
                {selected.aroundSeq !== null && (
                  <div className="inline-flex items-center gap-0.5 rounded-lg bg-secondary p-0.5" title={t.sessiongraph.windowTurnsLabel}>
                    {WINDOW_TURN_OPTIONS.map((n) => (
                      <button
                        key={n}
                        type="button"
                        className={miniSegBtn(windowTurns === n)}
                        aria-pressed={windowTurns === n}
                        disabled={busy}
                        onClick={() => refetch({ turns: n })}
                      >
                        ±{n}
                      </button>
                    ))}
                  </div>
                )}
              </div>

              <div className="inline-flex items-center gap-0.5 rounded-lg bg-secondary p-0.5" title={t.sessiongraph.budgetLabel}>
                {budgets.map((opt) => (
                  <button
                    key={opt.value}
                    type="button"
                    className={miniSegBtn(safeBudget === opt.value)}
                    aria-pressed={safeBudget === opt.value}
                    disabled={busy}
                    onClick={() => refetch({ maxChars: opt.value })}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2">
              <label className="gm-fold-toggle inline-flex cursor-pointer items-center gap-1.5 text-[11px] font-medium text-foreground select-none">
                <input
                  type="checkbox"
                  className="size-3.5 rounded accent-primary"
                  checked={inspectorFoldTools}
                  disabled={busy}
                  onChange={() => refetch({ foldTools: !inspectorFoldTools })}
                />
                <ShieldCheck size={12} className="text-primary" />
                <span>{t.sessiongraph.foldToolsLabel}</span>
              </label>

              <div className="flex flex-wrap items-center gap-2">
                {foldedCount > 0 && (
                  <Badge variant="secondary" className="font-mono text-[10px]">
                    {fmt(t.sessiongraph.foldedCountBadge, { count: foldedCount })}
                  </Badge>
                )}
                {inspectorData && inspectorData.budgetChars > 0 && (
                  <div className="flex items-center gap-1.5" title={t.sessiongraph.budgetLabel}>
                    <div
                      className="h-1.5 w-16 overflow-hidden rounded-full bg-secondary"
                      role="meter"
                      aria-label={t.sessiongraph.budgetLabel}
                      aria-valuemin={0}
                      aria-valuemax={inspectorData.budgetChars}
                      aria-valuenow={Math.max(0, Math.min(inspectorData.usedChars, inspectorData.budgetChars))}
                    >
                      <div
                        className={cn("h-full rounded-full transition-all", budgetFillClass)}
                        style={{ width: `${Math.round(budgetRatio * 100)}%` }}
                      />
                    </div>
                    <span className="font-mono text-[10px] text-muted-foreground tabular-nums">
                      {fmt(t.sessiongraph.budgetUsage, {
                        used: inspectorData.usedChars,
                        budget: inspectorData.budgetChars,
                      })}
                    </span>
                  </div>
                )}
                {inspectorData?.truncated && (
                  <Badge variant="warning" className="text-[10px]">
                    {t.sessiongraph.budgetTruncatedBadge}
                  </Badge>
                )}
              </div>
            </div>
          </div>
        )}

        {unsafeBudget && (
          <div className="rounded-lg bg-amber-500/12 px-3 py-1.5 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200" role="status" aria-live="polite">
            {zh
              ? "预算无效。请在上下文中选择不超过 200K 的预算，再翻页或切换会话。"
              : "Invalid budget. Select 200K or less in Context before paging or switching sessions."}
          </div>
        )}
        {inspectorLoading && (
          <div className="flex items-center gap-2 text-xs text-muted-foreground" role="status" aria-live="polite">
            <RefreshCw size={13} className="animate-spin" />
            <span>{t.sessiongraph.loadingWindow}</span>
            {inspectorData && (zh ? "复制和分享已停用。" : "Copy and share disabled.")}
          </div>
        )}
        {settingsMismatch && !inspectorLoading && (
          <div className="rounded-lg bg-amber-500/12 px-3 py-1.5 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200" role="status">
            {zh
              ? "仍显示旧设置的内容。刷新成功前已停用复制、分享和翻页。"
              : "Showing the previous settings. Copy, share and paging are disabled until refresh succeeds."}
          </div>
        )}
        {error && (
          <div
            className="gm-inspector-error flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
            role="alert"
          >
            <span>{memoryError(error, resolvedLocale)}</span>
            <Button type="button" variant="outline" size="sm" disabled={!online || busy} onClick={() => refetch()} className="h-7 px-2 text-xs">
              <RefreshCw size={12} />
              <span>{t.app.retry}</span>
            </Button>
          </div>
        )}
      </div>

      {tabs.filter(tab => tab !== inspectorTab).map(tab => (
        <div key={tab} role="tabpanel" id={`${id}-panel-${tab}`} aria-labelledby={`${id}-tab-${tab}`} hidden />
      ))}
      <div
        className="gm-inspector-scroll flex-1 overflow-y-auto px-4 py-3 outline-none"
        ref={inspectorScrollRef}
        role="tabpanel"
        aria-busy={
          inspectorTab === "files"
            ? sessionFilesLoading
            : inspectorTab === "lineage"
              ? sessionTraceLoading
              : busy
        }
        tabIndex={0}
        id={`${id}-panel-${inspectorTab}`}
        aria-labelledby={`${id}-tab-${inspectorTab}`}
        onKeyDown={handleEscape}
      >
        {tabError ? (
          <div
            className="gm-inspector-error flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
            role="alert"
          >
            <span>{tabError}</span>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => {
                document.getElementById(id + "-tab-" + inspectorTab)?.focus();
                onTabChange(inspectorTab);
              }}
            >
              {t.app.retry}
            </Button>
          </div>
        ) : inspectorTab === "files" ? (
          sessionFilesLoading ? (
            <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground" role="status" aria-live="polite">
              <RefreshCw size={14} className="animate-spin" />
              <span>{t.sessiongraph.filesLoading}</span>
            </div>
          ) : visibleSessionFiles.length === 0 ? (
            <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
              {t.sessiongraph.filesEmpty}
            </div>
          ) : (
            <div className="flex flex-col gap-2">
              {visibleSessionFiles.map((file) => (
                <div
                  key={file.path}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-secondary/40 px-3 py-2.5"
                >
                  <div className="flex min-w-0 flex-1 items-center gap-2">
                    <FileCode2 size={14} className="shrink-0 text-violet-600 dark:text-violet-300" />
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-mono text-xs font-semibold text-foreground">
                        {shortBaseName(file.path)}
                      </div>
                      <div className="truncate font-mono text-[10px] text-muted-foreground" title={file.path}>
                        {file.path}
                      </div>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <Badge variant="secondary" className="font-mono text-[10px]">
                      {formatCounts(t.sessiongraph.touchedCountBadge, { count: file.count })}
                    </Badge>
                    <Button type="button" variant="ghost" size="sm" className="h-6 px-2 text-[11px]" onClick={() => onTraceFile(file.path)}>
                      {t.sessiongraph.modeTouched}
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          )
        ) : inspectorTab === "lineage" ? (
          sessionTraceLoading ? (
            <div className="flex items-center gap-2 py-6 text-xs text-muted-foreground" role="status" aria-live="polite">
              <RefreshCw size={14} className="animate-spin" />
              <span>{t.sessiongraph.lineageLoading}</span>
            </div>
          ) : !sessionTrace || lineageCount === 0 ? (
            <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
              {t.sessiongraph.lineageEmpty}
            </div>
          ) : (
            <div className="flex flex-col gap-3">
              {sessionTrace.ancestors && sessionTrace.ancestors.length > 0 && (
                <div className="flex flex-col gap-1.5">
                  <div className="text-[11px] font-semibold text-muted-foreground">
                    {t.sessiongraph.lineageAncestors}
                  </div>
                  {[...sessionTrace.ancestors].reverse().map((anc) => (
                    <button
                      key={anc.sessionId}
                      type="button"
                      className="gm-lineage-card flex cursor-pointer flex-col gap-1 rounded-xl bg-secondary/45 px-3 py-2.5 text-left transition-colors outline-none hover:bg-secondary/80 focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                      disabled={unsafeBudget}
                      onClick={() =>
                        onSelectSessionById(
                          anc.sessionId,
                          anc.source,
                          anc.title || t.sessiongraph.untitledSession,
                          anc.workspace,
                          selected.node
                        )
                      }
                    >
                      <div className="flex items-center gap-1.5">
                        <Badge className={cn("text-[10px]", sourceBadgeClass(anc.source))}>
                          {sourceLabel(anc.source)}
                        </Badge>
                        <span className="truncate text-xs font-semibold text-foreground">
                          {anc.title || t.sessiongraph.untitledSession}
                        </span>
                      </div>
                      <div className="font-mono text-[10px] text-muted-foreground">
                        {anc.sessionId.slice(0, 14)} · {shortBaseName(anc.workspace)}
                      </div>
                    </button>
                  ))}
                </div>
              )}

              <div className="flex items-center gap-2 rounded-xl bg-primary/12 px-3 py-2 ring-1 ring-inset ring-primary/30">
                <Badge className="border-transparent bg-primary text-primary-foreground text-[10px]">
                  {t.sessiongraph.lineageCurrent}
                </Badge>
                <span className="truncate text-xs font-semibold text-foreground">{selected.title}</span>
              </div>

              {sessionTrace.descendants && sessionTrace.descendants.length > 0 && (
                <div className="flex flex-col gap-1.5">
                  <div className="text-[11px] font-semibold text-muted-foreground">
                    {t.sessiongraph.lineageDescendants}
                  </div>
                  {renderTraceNodes(sessionTrace.descendants)}
                </div>
              )}
            </div>
          )
        ) : inspectorData ? (
          <div className="flex flex-col gap-3">
            {/* Upward L3 Pagination */}
            {inspectorData.prevSeq != null && (
              <div className="gm-inspector-top-pager flex justify-center">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={pageDisabled}
                  onClick={() => void loadPage(onLoadEarlier)}
                >
                  {inspectorLoadingEarlier ? <RefreshCw size={12} className="animate-spin" /> : <ChevronUp size={12} />}
                  <span role="status" aria-live="polite">
                    {inspectorLoadingEarlier ? t.sessiongraph.loadingEarlierBtn : t.sessiongraph.loadEarlierBtn}
                  </span>
                </Button>
              </div>
            )}

            {inspectorData.entries.length === 0 ? (
              <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
                {t.sessiongraph.windowEmpty}
              </div>
            ) : (
              <div className="flex flex-col gap-2.5">
                {inspectorData.entries.map(entry => {
                  const idx = occurrences.get(entry.seq) ?? 0;
                  occurrences.set(entry.seq, idx + 1);
                  const entryKey = `${selected.rowKey}:${entry.seq}:${idx}`;
                  const isAnchored =
                    selected.anchorStartSeq >= 0 &&
                    entry.seq >= selected.anchorStartSeq &&
                    entry.seq <= selected.anchorEndSeq;
                  const evState = expandedEvents[entryKey];
                  const eventSeq = entry.eventSeq ?? entry.seq;
                  const summary = entry.toolSummary;
                  const hasSummaryDetails = Boolean(
                    summary?.toolName ||
                      summary?.path ||
                      summary?.status ||
                      summary?.exitCode != null ||
                      summary?.errorHint
                  );
                  const copyEvKey = `ev:${entryKey}`;
                  const copyMsgKey = `msg:${entryKey}`;
                  const isToolLike = entry.kind === "tool" || entry.kind === "tool_result";

                  return (
                    <div
                      key={entryKey}
                      className={cn(
                        "gm-msg flex flex-col gap-2 rounded-xl px-3.5 py-2.5 transition-colors",
                        isAnchored
                          ? "anchored border-l-2 border-l-primary bg-primary/10 ring-1 ring-inset ring-primary/30 dark:bg-primary/14"
                          : entry.kind === "user"
                            ? "bg-blue-500/7 dark:bg-blue-400/9"
                            : "bg-secondary/40"
                      )}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <Badge className={cn("text-[10px]", entryKindBadgeClass(entry.kind))}>
                            {entryKindLabel(entry.kind)}
                          </Badge>
                          <span className="font-mono text-[10px] text-muted-foreground">{`#${entry.seq}`}</span>
                          {typeof entry.turn === "number" && (
                            <span className="font-mono text-[10px] text-muted-foreground">{`T${entry.turn}`}</span>
                          )}
                          {isAnchored && (
                            <Badge className="border-transparent bg-primary text-primary-foreground text-[10px]">
                              {t.sessiongraph.anchorLabel}
                            </Badge>
                          )}
                        </div>
                        <div className="flex items-center gap-1.5">
                          {!entry.folded && (
                            <button
                              type="button"
                              className={cn(
                                "inline-flex size-6 cursor-pointer items-center justify-center rounded-md transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
                                copiedKey === copyMsgKey
                                  ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                  : "text-muted-foreground hover:bg-secondary hover:text-foreground"
                              )}
                              title={t.sessiongraph.copyMsgTooltip}
                              aria-label={t.sessiongraph.copyMsgTooltip}
                              disabled={blocked}
                              onClick={() => onCopyText(copyMsgKey, entry.text)}
                            >
                              {copiedKey === copyMsgKey ? <Check size={11} /> : <Copy size={11} />}
                            </button>
                          )}
                          <span className="font-mono text-[10px] text-muted-foreground tabular-nums">
                            {formatDateTime(entry.time, resolvedLocale)}
                          </span>
                        </div>
                      </div>

                      {entry.folded ? (
                        <div className="flex flex-col gap-2 rounded-lg bg-background/60 p-2.5">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div className="flex min-w-0 flex-wrap items-center gap-1.5 text-[11px]">
                              <Terminal size={12} className="shrink-0 text-muted-foreground" />
                              {summary?.toolName && (
                                <span className="font-mono font-semibold text-foreground">
                                  {summary.toolName}
                                </span>
                              )}
                              {summary?.path && isRealFilePath(summary.path) && (
                                <span className="max-w-[240px] truncate font-mono text-muted-foreground" title={summary.path}>
                                  {summary.path}
                                </span>
                              )}
                              {summary?.status && (
                                <Badge variant={summary.status === "error" ? "destructive" : "secondary"} className="text-[10px]">
                                  {summary.status}
                                </Badge>
                              )}
                              {summary?.exitCode != null && (
                                <span className="font-mono text-[10px] text-muted-foreground">
                                  {fmt(t.sessiongraph.toolExitCodeLabel, {
                                    code: summary.exitCode,
                                  })}
                                </span>
                              )}
                              <span className="font-mono text-[10px] text-muted-foreground">
                                {formatCounts(t.sessiongraph.foldedBadge, {
                                  chars: entry.originalChars ?? entry.text.length,
                                })}
                              </span>
                            </div>

                            <Button
                              type="button"
                              variant="outline"
                              size="sm"
                              className="h-6 px-2 text-[11px]"
                              aria-expanded={!!evState?.open}
                              disabled={!online || blocked || Boolean(evState?.loading)}
                              onClick={() => onToggleRawEvent(entryKey, eventSeq)}
                            >
                              {evState?.open ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                              <span>
                                {evState?.open ? t.sessiongraph.collapseToolBtn : t.sessiongraph.expandToolBtn}
                              </span>
                            </Button>
                          </div>

                          {summary?.errorHint ? (
                            <div className="rounded-md bg-destructive/10 px-2.5 py-1.5 font-mono text-[11px] text-destructive dark:bg-destructive/18 dark:text-red-200 break-all">
                              {summary.errorHint}
                            </div>
                          ) : !hasSummaryDetails ? (
                            <div className="font-mono text-[11px] text-muted-foreground whitespace-pre-wrap break-all">
                              {entry.text}
                            </div>
                          ) : null}

                          {evState?.open && (
                            <div className="border-t border-border/70 pt-2">
                              <RawEventDetail
                                state={evState}
                                seq={eventSeq}
                                online={online}
                                blocked={blocked}
                                copied={copiedKey === copyEvKey}
                                onRetry={() => onToggleRawEvent(entryKey, eventSeq, true)}
                                onCopy={text => onCopyText(copyEvKey, text)}
                              />
                            </div>
                          )}
                        </div>
                      ) : isToolLike ? (
                        <div className="overflow-x-auto rounded-lg bg-background/60 p-2.5 font-mono text-[11px] leading-relaxed text-foreground whitespace-pre-wrap break-words">
                          {entry.text}
                        </div>
                      ) : (
                        <MarkdownLite
                          text={entry.text}
                          highlightTerms={highlightTerms}
                          copyDisabled={blocked}
                          plainTextLabel={zh ? "纯文本" : "text"}
                          copyLabel={t.sessiongraph.codeCopyBtn}
                          copiedLabel={t.sessiongraph.codeCopiedBadge}
                        />
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            {inspectorData.truncated && inspectorData.nextSeq != null && (
              <div className="gm-inspector-footer flex justify-center pt-1 pb-2">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={pageDisabled}
                  onClick={() => void loadPage(onLoadMore)}
                >
                  {inspectorLoadingMore ? <RefreshCw size={12} className="animate-spin" /> : <ChevronDown size={12} />}
                  <span role="status" aria-live="polite">
                    {inspectorLoadingMore
                      ? t.sessiongraph.loadingMoreBtn
                      : fmt(t.sessiongraph.loadMoreNextSeq, {
                          seq: inspectorData.nextSeq,
                        })}
                  </span>
                </Button>
              </div>
            )}
          </div>
        ) : null}
      </div>
    </div>
  );
};
