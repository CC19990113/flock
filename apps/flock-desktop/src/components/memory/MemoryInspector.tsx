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
import { ignoreKey } from "../ui/keyboard";
import { UiTooltip } from "../ui/Tooltip";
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
  ENTRY_KIND_TONE,
  extractHighlightTerms,
  isRealFilePath,
  shortBaseName,
  SOURCE_TONE,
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

function RawEventDetail({ state, seq, online, blocked, copied, onRetry, onCopy }: {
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

  if (state.loading) return (
    <div className="gm-feed-loading" role="status" aria-live="polite">
      <RefreshCw size={12} className="spin" />
      <span>{t.sessiongraph.loadingEvent}</span>
    </div>
  );
  if (!raw?.ok) return (
    <div className="gm-inspector-error" role="alert">
      <span>{memoryError(state.error || raw?.error, resolvedLocale)}</span>
      <button type="button" className="btn btn-sm" disabled={!online || blocked} onClick={onRetry}>
        <RefreshCw size={12} />
        <span>{t.app.retry}</span>
      </button>
    </div>
  );
  return (
    <>
      <div className="gm-raw-head mono">
        <span>{`${raw.type} · seq #${seq}`}</span>
        <button
          type="button"
          className={`gm-id-btn mono ${copied ? "copied" : ""}`}
          disabled={blocked}
          onClick={() => onCopy(raw.full)}
        >
          {copied ? <Check size={11} /> : <Copy size={11} />}
          <span>{copied ? t.sessiongraph.copiedBadge : t.sessiongraph.copyRawBtn}</span>
        </button>
      </div>
      {raw.truncated && (
        <div className="gm-raw-head">
          <span>{zh ? `共 ${raw.totalChars} 个字符` : `${raw.totalChars} characters total`}</span>
          <button
            type="button"
            className="btn btn-sm"
            aria-expanded={expanded}
            onClick={() => setExpandedEvent(expanded ? null : state.event)}
          >
            {expanded ? (zh ? "收起" : "Collapse") : (zh ? "展开全文" : "Show full event")}
          </button>
        </div>
      )}
      <pre className="gm-raw-pre mono">{expanded ? raw.full : raw.preview}</pre>
    </>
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
  const decoded = useMemo(() => response === null ? null : decodeInspectorSessionResponse(response), [response]);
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

  // Paging and lineage navigation capture the parent's budget. Refetch first if invalid.
  const pageDisabled = !online || blocked || busy || unsafeBudget;
  const pageLock = useRef(false);
  const loadPage = async (load: () => void | Promise<void>) => {
    if (pageDisabled || pageLock.current) return;
    pageLock.current = true;
    try {
      // Legacy callbacks discard their promise. Keep the lock through this task's
      // microtasks so React can commit the parent's loading flags.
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

  const highlightTerms = useMemo(
    () => extractHighlightTerms(activeQuery),
    [activeQuery]
  );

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

  const budgetTone =
    inspectorData?.truncated || budgetRatio >= 0.9
      ? "danger"
      : budgetRatio >= 0.7
        ? "warn"
        : "ok";

  const renderTraceNodes = (nodes: SessionGraphTraceNode[], depth = 0): React.ReactNode =>
    nodes.map((node) => {
      const s = node.session;
      return (
        <div key={s.sessionId} className="gm-lineage-branch" style={{ marginLeft: depth * 14 }}>
          <button
            type="button"
            className="gm-lineage-card"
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
            <div className="gm-card-head">
              <div className="gm-card-title-group">
                <span className={`pill ${SOURCE_TONE[s.source] ?? "slate"}`}>
                  {sourceLabel(s.source)}
                </span>
                <span className="gm-card-title">
                  {s.title || t.sessiongraph.untitledSession}
                </span>
              </div>
              <span className="gm-card-time mono">
                {formatDateTime(s.lastAt || s.createdAt, resolvedLocale)}
              </span>
            </div>
            <div className="gm-lineage-meta mono">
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
    const digestPreview = entries.slice(0, 3)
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
    <>
      <div className="gm-inspector-head" onKeyDown={handleEscape}>
        <div className="gm-inspector-title-row">
          <button
            type="button"
            className="btn btn-sm gm-back-btn"
            onClick={onClose}
          >
            <ArrowLeft size={13} />
            <span>{t.sessiongraph.inspectorBackBtn}</span>
          </button>
          <span className={`pill ${SOURCE_TONE[selected.source] ?? "slate"}`} title={sourceLabel(selected.source)}>
            {sourceLabel(selected.source)}
          </span>
          <div className="gm-inspector-title" title={selected.title}>
            {selected.title}
          </div>
          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
            <button
              type="button"
              className="gm-mini-action gm-send-header-btn"
              aria-label={t.sessiongraph.sendToCollabBtn}
              disabled={blocked}
              onClick={event => { event.currentTarget.focus({ preventScroll: true }); handleShareInspector(); }}
            >
              <Send size={12} />
              <span className="gm-hide-narrow">{t.sessiongraph.sendToCollabBtn}</span>
            </button>
          </UiTooltip>
          <button
            type="button"
            className="gm-icon-close"
            title={t.sessiongraph.inspectorCloseBtn}
            aria-label={t.sessiongraph.inspectorCloseBtn}
            onClick={onClose}
          >
            <X size={14} />
          </button>
        </div>

        <div className="gm-inspector-meta">
          <button
            type="button"
            className={`gm-id-btn mono ${
              copiedKey === `insp:${selected.sessionId}` ? "copied" : ""
            }`}
            title={t.sessiongraph.copySessionTooltip}
            aria-label={t.sessiongraph.copySessionTooltip}
            disabled={blocked}
            onClick={() => onCopyText(`insp:${selected.sessionId}`, selected.sessionId)}
          >
            {copiedKey === `insp:${selected.sessionId}` ? (
              <Check size={11} />
            ) : (
              <Copy size={11} />
            )}
            <span>{selected.sessionId}</span>
          </button>
          {selected.workspace && (
            <span className="gm-inspector-ws mono" title={selected.workspace}>
              <FolderGit2 size={11} />
              <span>{selected.workspace}</span>
            </span>
          )}
        </div>

        {/* Inspector Sub-Tabs & Export Actions */}
        <div className="gm-insp-tabs-row">
          <div className="gm-insp-tabs" role="tablist" aria-label={selected.title}>
            <button
              type="button"
              role="tab"
              {...tabProps("context")}
              className={`gm-insp-tab ${inspectorTab === "context" ? "active" : ""}`}
            >
              <Layers size={12} />
              <span>{t.sessiongraph.inspectorTabContext}</span>
            </button>
            <button
              type="button"
              role="tab"
              {...tabProps("files")}
              className={`gm-insp-tab ${inspectorTab === "files" ? "active" : ""}`}
            >
              <FileCode2 size={12} />
              <span>{t.sessiongraph.inspectorTabFiles}</span>
              {sessionFiles !== null && visibleSessionFiles.length > 0 && (
                <span className="gm-tab-count mono">{visibleSessionFiles.length}</span>
              )}
            </button>
            <button
              type="button"
              role="tab"
              {...tabProps("lineage")}
              className={`gm-insp-tab ${inspectorTab === "lineage" ? "active" : ""}`}
            >
              <GitBranch size={12} />
              <span>{t.sessiongraph.inspectorTabLineage}</span>
              {sessionTrace !== null && lineageCount > 0 && (
                <span className="gm-tab-count mono">{lineageCount}</span>
              )}
            </button>
          </div>

          {inspectorTab === "context" && inspectorData && (
            <div className="gm-insp-actions">
              {selected.anchorStartSeq >= 0 && (
                <button
                  type="button"
                  className="gm-mini-action"
                  title={t.sessiongraph.jumpToAnchorBtn}
                  aria-label={t.sessiongraph.jumpToAnchorBtn}
                  disabled={blocked}
                  onClick={jumpToAnchor}
                >
                  <Crosshair size={12} />
                </button>
              )}
              <button
                type="button"
                className={`gm-mini-action ${
                  copiedKey === `md:${selected.sessionId}` ? "copied" : ""
                }`}
                title={t.sessiongraph.copyMarkdownBtn}
                aria-label={t.sessiongraph.copyMarkdownBtn}
                disabled={blocked}
                onClick={() =>
                  onCopyText(
                    `md:${selected.sessionId}`,
                    buildContextMarkdown(selected, inspectorData)
                  )
                }
              >
                {copiedKey === `md:${selected.sessionId}` ? (
                  <Check size={12} />
                ) : (
                  <Copy size={12} />
                )}
                <span>
                  {copiedKey === `md:${selected.sessionId}`
                    ? t.sessiongraph.copiedMarkdownBadge
                    : "MD"}
                </span>
              </button>
            </div>
          )}
        </div>

        {/* Safety Valve Control Bar (Context Tab) */}
        {inspectorTab === "context" && (
          <div className="gm-valves-panel">
            <div className="gm-valves-bar">
              <div className="gm-valves-left">
                <span className="gm-anchor-pill mono">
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
                  <div className="gm-mini-seg" title={t.sessiongraph.windowTurnsLabel}>
                    {WINDOW_TURN_OPTIONS.map((n) => (
                      <button
                        key={n}
                        type="button"
                        className={`gm-mini-seg-btn mono ${windowTurns === n ? "active" : ""}`}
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

              <div className="gm-valves-right">
                <div className="gm-mini-seg" title={t.sessiongraph.budgetLabel}>
                  {budgets.map((opt) => (
                    <button
                      key={opt.value}
                      type="button"
                      className={`gm-mini-seg-btn mono ${
                        safeBudget === opt.value ? "active" : ""
                      }`}
                      aria-pressed={safeBudget === opt.value}
                      disabled={busy}
                      onClick={() => refetch({ maxChars: opt.value })}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            <div className="gm-fold-bar">
              <label className="gm-fold-toggle">
                <input
                  type="checkbox"
                  checked={inspectorFoldTools}
                  disabled={busy}
                  onChange={() => refetch({ foldTools: !inspectorFoldTools })}
                />
                <ShieldCheck size={13} />
                <span>{t.sessiongraph.foldToolsLabel}</span>
              </label>

              <div className="gm-fold-bar-right">
                {foldedCount > 0 && (
                  <span className="gm-folded-count-pill mono">
                    {fmt(t.sessiongraph.foldedCountBadge, { count: foldedCount })}
                  </span>
                )}
                {inspectorData && inspectorData.budgetChars > 0 && (
                  <div className="gm-budget-meter" title={t.sessiongraph.budgetLabel}>
                    <div className="gm-budget-track" role="meter" aria-label={t.sessiongraph.budgetLabel}
                      aria-valuemin={0} aria-valuemax={inspectorData.budgetChars}
                      aria-valuenow={Math.max(0, Math.min(inspectorData.usedChars, inspectorData.budgetChars))}>
                      <div
                        className={`gm-budget-fill ${budgetTone}`}
                        style={{ width: `${Math.round(budgetRatio * 100)}%` }}
                      />
                    </div>
                    <span className="mono gm-budget-text">
                      {fmt(t.sessiongraph.budgetUsage, {
                        used: inspectorData.usedChars,
                        budget: inspectorData.budgetChars,
                      })}
                    </span>
                  </div>
                )}
                {inspectorData?.truncated && (
                  <span className="pill amber">{t.sessiongraph.budgetTruncatedBadge}</span>
                )}
              </div>
            </div>
          </div>
        )}
        {unsafeBudget && (
          <div role="status" aria-live="polite">
            {zh
              ? "预算无效。请在上下文中选择不超过 200K 的预算，再翻页或切换会话。"
              : "Invalid budget. Select 200K or less in Context before paging or switching sessions."}
          </div>
        )}
        {inspectorLoading && (
          <div className="gm-feed-loading" role="status" aria-live="polite">
            <RefreshCw size={14} className="spin" />
            <span>{t.sessiongraph.loadingWindow}</span>
            {inspectorData && (zh ? "复制和分享已停用。" : "Copy and share disabled.")}
          </div>
        )}
        {settingsMismatch && !inspectorLoading && <div role="status">
          {zh ? "仍显示旧设置的内容。刷新成功前已停用复制、分享和翻页。" :
            "Showing the previous settings. Copy, share and paging are disabled until refresh succeeds."}
        </div>}
        {error && (
          <div className="gm-inspector-error" role="alert">
            <span>{memoryError(error, resolvedLocale)}</span>
            <button type="button" className="btn btn-sm" disabled={!online || busy} onClick={() => refetch()}>
              <RefreshCw size={12} />
              <span>{t.app.retry}</span>
            </button>
          </div>
        )}
      </div>

      {tabs.filter(tab => tab !== inspectorTab).map(tab => (
        <div key={tab} role="tabpanel" id={`${id}-panel-${tab}`} aria-labelledby={`${id}-tab-${tab}`} hidden />
      ))}
      <div
        className="gm-inspector-scroll"
        ref={inspectorScrollRef}
        role="tabpanel"
        aria-busy={inspectorTab === "files" ? sessionFilesLoading : inspectorTab === "lineage" ? sessionTraceLoading : busy}
        tabIndex={0}
        id={`${id}-panel-${inspectorTab}`}
        aria-labelledby={`${id}-tab-${inspectorTab}`}
        onKeyDown={handleEscape}
      >
        {tabError ? (
          <div className="gm-inspector-error" role="alert">
            <span>{tabError}</span>
            <button type="button" className="btn btn-sm" onClick={() => {
              document.getElementById(id + "-tab-" + inspectorTab)?.focus();
              onTabChange(inspectorTab);
            }}>{t.app.retry}</button>
          </div>
        ) : inspectorTab === "files" ? (
          sessionFilesLoading ? (
            <div className="gm-feed-loading" role="status" aria-live="polite">
              <RefreshCw size={14} className="spin" />
              <span>{t.sessiongraph.filesLoading}</span>
            </div>
          ) : visibleSessionFiles.length === 0 ? (
            <div className="gm-empty-inline">{t.sessiongraph.filesEmpty}</div>
          ) : (
            <div className="gm-card-list">
              {visibleSessionFiles.map((file) => (
                <div key={file.path} className="gm-session-file-row">
                  <div className="gm-session-file-main">
                    <FileCode2 size={13} style={{ color: "var(--purple)", flexShrink: 0 }} />
                    <div className="gm-session-file-copy">
                      <span className="gm-session-file-name mono">
                        {shortBaseName(file.path)}
                      </span>
                      <span className="gm-session-file-path mono" title={file.path}>
                        {file.path}
                      </span>
                    </div>
                  </div>
                  <div className="gm-session-file-right">
                    <span className="gm-meta-chip mono">
                      {formatCounts(t.sessiongraph.touchedCountBadge, { count: file.count })}
                    </span>
                    <button
                      type="button"
                      className="gm-id-btn"
                      onClick={() => onTraceFile(file.path)}
                    >
                      {t.sessiongraph.modeTouched}
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )
        ) : inspectorTab === "lineage" ? (
          sessionTraceLoading ? (
            <div className="gm-feed-loading" role="status" aria-live="polite">
              <RefreshCw size={14} className="spin" />
              <span>{t.sessiongraph.lineageLoading}</span>
            </div>
          ) : !sessionTrace || lineageCount === 0 ? (
            <div className="gm-empty-inline">{t.sessiongraph.lineageEmpty}</div>
          ) : (
            <div className="gm-lineage-wrap">
              {sessionTrace.ancestors && sessionTrace.ancestors.length > 0 && (
                <div className="gm-lineage-group">
                  <div className="gm-section-label">{t.sessiongraph.lineageAncestors}</div>
                  {[...sessionTrace.ancestors].reverse().map((anc) => (
                    <button
                      key={anc.sessionId}
                      type="button"
                      className="gm-lineage-card"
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
                      <div className="gm-card-head">
                        <div className="gm-card-title-group">
                          <span className={`pill ${SOURCE_TONE[anc.source] ?? "slate"}`}>
                            {sourceLabel(anc.source)}
                          </span>
                          <span className="gm-card-title">
                            {anc.title || t.sessiongraph.untitledSession}
                          </span>
                        </div>
                      </div>
                      <div className="gm-lineage-meta mono">
                        {anc.sessionId.slice(0, 14)} · {shortBaseName(anc.workspace)}
                      </div>
                    </button>
                  ))}
                </div>
              )}

              <div className="gm-lineage-current">
                <span className="pill blue">{t.sessiongraph.lineageCurrent}</span>
                <span className="gm-card-title">{selected.title}</span>
              </div>

              {sessionTrace.descendants && sessionTrace.descendants.length > 0 && (
                <div className="gm-lineage-group">
                  <div className="gm-section-label">{t.sessiongraph.lineageDescendants}</div>
                  {renderTraceNodes(sessionTrace.descendants)}
                </div>
              )}
            </div>
          )
        ) : inspectorData ? (
          <>
            {/* Upward L3 Pagination */}
            {inspectorData.prevSeq != null && (
              <div className="gm-inspector-top-pager">
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={pageDisabled}
                  onClick={() => void loadPage(onLoadEarlier)}
                >
                  {inspectorLoadingEarlier ? (
                    <RefreshCw size={12} className="spin" />
                  ) : (
                    <ChevronUp size={12} />
                  )}
                  <span role="status" aria-live="polite">
                    {inspectorLoadingEarlier
                      ? t.sessiongraph.loadingEarlierBtn
                      : t.sessiongraph.loadEarlierBtn}
                  </span>
                </button>
              </div>
            )}

            {inspectorData.entries.length === 0 ? (
              <div className="gm-empty-inline">{t.sessiongraph.windowEmpty}</div>
            ) : (
              <div className="gm-transcript">
                {inspectorData.entries.map(entry => {
                  const idx = occurrences.get(entry.seq) ?? 0;
                  occurrences.set(entry.seq, idx + 1);
                  const entryKey = `${selected.rowKey}:${entry.seq}:${idx}`;
                  const isAnchored =
                    selected.anchorStartSeq >= 0 &&
                    entry.seq >= selected.anchorStartSeq &&
                    entry.seq <= selected.anchorEndSeq;
                  const kindTone = ENTRY_KIND_TONE[entry.kind] ?? "slate";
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
                  const isToolLike =
                    entry.kind === "tool" || entry.kind === "tool_result";

                  return (
                    <div
                      key={entryKey}
                      className={`gm-msg kind-${entry.kind} ${isAnchored ? "anchored" : ""}`}
                    >
                      <div className="gm-msg-head">
                        <div className="gm-msg-meta">
                          <span className={`pill ${kindTone}`}>
                            {entryKindLabel(entry.kind)}
                          </span>
                          <span className="gm-msg-seq mono">{`#${entry.seq}`}</span>
                          {typeof entry.turn === "number" && (
                            <span className="gm-msg-turn mono">{`T${entry.turn}`}</span>
                          )}
                          {isAnchored && (
                            <span className="gm-msg-anchor-tag">
                              {t.sessiongraph.anchorLabel}
                            </span>
                          )}
                        </div>
                        <div className="gm-msg-head-right">
                          {!entry.folded && (
                            <button
                              type="button"
                              className={`gm-msg-copy ${
                                copiedKey === copyMsgKey ? "copied" : ""
                              }`}
                              title={t.sessiongraph.copyMsgTooltip}
                              aria-label={t.sessiongraph.copyMsgTooltip}
                              disabled={blocked}
                              onClick={() => onCopyText(copyMsgKey, entry.text)}
                            >
                              {copiedKey === copyMsgKey ? (
                                <Check size={11} />
                              ) : (
                                <Copy size={11} />
                              )}
                            </button>
                          )}
                          <span className="gm-card-time mono">
                            {formatDateTime(entry.time, resolvedLocale)}
                          </span>
                        </div>
                      </div>

                      {entry.folded ? (
                        <div className="gm-folded-box">
                          <div className="gm-folded-bar">
                            <div className="gm-folded-info">
                              <Terminal size={12} style={{ flexShrink: 0 }} />
                              {summary?.toolName && (
                                <span className="gm-folded-name mono">
                                  {summary.toolName}
                                </span>
                              )}
                              {summary?.path && isRealFilePath(summary.path) && (
                                <span className="gm-folded-path mono" title={summary.path}>
                                  {summary.path}
                                </span>
                              )}
                              {summary?.status && (
                                <span
                                  className={`pill ${
                                    summary.status === "error" ? "red" : "slate"
                                  }`}
                                >
                                  {summary.status}
                                </span>
                              )}
                              {summary?.exitCode != null && (
                                <span className="gm-meta-chip mono">
                                  {fmt(t.sessiongraph.toolExitCodeLabel, {
                                    code: summary.exitCode,
                                  })}
                                </span>
                              )}
                              <span className="gm-meta-chip mono">
                                {formatCounts(t.sessiongraph.foldedBadge, {
                                  chars: entry.originalChars ?? entry.text.length,
                                })}
                              </span>
                            </div>

                            <button
                              type="button"
                              className="btn btn-sm gm-expand-btn"
                          aria-expanded={!!evState?.open}
                              disabled={!online || blocked || Boolean(evState?.loading)}
                              onClick={() => onToggleRawEvent(entryKey, eventSeq)}
                            >
                              {evState?.open ? (
                                <ChevronUp size={12} />
                              ) : (
                                <ChevronDown size={12} />
                              )}
                              <span>
                                {evState?.open
                                  ? t.sessiongraph.collapseToolBtn
                                  : t.sessiongraph.expandToolBtn}
                              </span>
                            </button>
                          </div>

                          {summary?.errorHint ? (
                            <div className="gm-folded-error mono">{summary.errorHint}</div>
                          ) : !hasSummaryDetails ? (
                            <div className="gm-folded-fallback mono">{entry.text}</div>
                          ) : null}

                          {evState?.open && (
                            <div className="gm-raw-detail">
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
                        <div className="gm-msg-text mono">{entry.text}</div>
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
              <div className="gm-inspector-footer">
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={pageDisabled}
                  onClick={() => void loadPage(onLoadMore)}
                >
                  {inspectorLoadingMore ? (
                    <RefreshCw size={12} className="spin" />
                  ) : (
                    <ChevronDown size={12} />
                  )}
                  <span role="status" aria-live="polite">
                    {inspectorLoadingMore
                      ? t.sessiongraph.loadingMoreBtn
                      : fmt(t.sessiongraph.loadMoreNextSeq, {
                          seq: inspectorData.nextSeq,
                        })}
                  </span>
                </button>
              </div>
            )}
          </>
        ) : null}
      </div>
    </>
  );
};
