import React, { useMemo } from "react";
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
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { UiTooltip } from "../ui/Tooltip";
import type {
  SessionGraphSessionResponse,
  SessionGraphTouchedFile,
  SessionGraphTraceNode,
  SessionGraphTraceResponse,
} from "../../types";
import { MarkdownLite } from "./MarkdownLite";
import {
  BUDGET_OPTIONS,
  buildContextMarkdown,
  countTraceDescendants,
  ENTRY_KIND_TONE,
  extractHighlightTerms,
  formatRawEventPayload,
  isRealFilePath,
  shortBaseName,
  SOURCE_TONE,
  WINDOW_TURN_OPTIONS,
  type ExpandedEventState,
  type InspectorTab,
  type SelectedTarget,
  type ShareMemoryPayload,
} from "./memoryUtils";

interface MemoryInspectorProps {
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
  inspectorContinuationError: string | null;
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
  onReloadWindow: () => void;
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

// The merged window retains entry objects across prepends. These IDs only track
// rendered rows and their expansion state, never equality between API records.
const localRowIds = new WeakMap<SessionGraphSessionResponse["entries"][number], number>();
let nextRowId = 0;
function inspectorRowKey(target: string, entry: SessionGraphSessionResponse["entries"][number]) {
  let id = localRowIds.get(entry);
  if (id === undefined) {
    id = ++nextRowId;
    localRowIds.set(entry, id);
  }
  return JSON.stringify([target, id]);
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
  inspectorContinuationError,
  inspectorData,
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
  onReloadWindow,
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
  const { t, resolvedLocale } = usePreferences();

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
                {fmt(t.sessiongraph.recentSessionMeta, {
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
    const windowStart =
      inspectorData?.window?.startSeq ??
      (inspectorData && inspectorData.entries.length > 0
        ? inspectorData.entries[0].seq
        : Math.max(0, selected.anchorStartSeq));
    const windowEnd =
      inspectorData?.window?.endSeq ??
      (inspectorData && inspectorData.entries.length > 0
        ? inspectorData.entries[inspectorData.entries.length - 1].seq
        : Math.max(0, selected.anchorEndSeq));
    const seqRange = inspectorData ? `seq ${windowStart}..${windowEnd}` : undefined;
    const digestPreview = inspectorData
      ? inspectorData.entries
          .slice(0, 3)
          .map((e) => `- **${entryKindLabel(e.kind)} (#${e.seq}):** ${e.text.slice(0, 200)}`)
          .join("\n")
      : `**${selected.title}** (\`${selected.source}\` · \`${selected.sessionId}\`)`;

    onShareMemory({
      title: selected.title,
      source: selected.source,
      sessionId: selected.sessionId,
      workspace: selected.workspace,
      seqRange,
      digestText: `**${selected.title}**\n${digestPreview}`,
      markdownText: inspectorData
        ? buildContextMarkdown(selected, inspectorData)
        : undefined,
    });
  };

  const renderInspectorAlert = (message: string) => (
    <div className="gm-inspector-error" role="alert">
      <span>{message}</span>
      <button
        type="button"
        className="btn btn-sm"
        disabled={!online || inspectorLoading}
        onClick={onReloadWindow}
      >
        <RefreshCw size={12} />
        <span>{t.sessiongraph.inspectorReloadBtn}</span>
      </button>
    </div>
  );

  return (
    <>
      <div className="gm-inspector-head">
        <div className="gm-inspector-title-row">
          <button
            type="button"
            className="btn btn-sm gm-back-btn"
            onClick={onClose}
          >
            <ArrowLeft size={13} />
            <span>{t.sessiongraph.inspectorBackBtn}</span>
          </button>
          <span className={`pill ${SOURCE_TONE[selected.source] ?? "slate"}`}>
            {sourceLabel(selected.source)}
          </span>
          <div className="gm-inspector-title" title={selected.title}>
            {selected.title}
          </div>
          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
            <button
              type="button"
              className="gm-mini-action gm-send-header-btn"
              onClick={handleShareInspector}
            >
              <Send size={12} />
              <span className="gm-hide-narrow">{t.sessiongraph.sendToCollabBtn}</span>
            </button>
          </UiTooltip>
          <button
            type="button"
            className="gm-icon-close"
            title={t.sessiongraph.inspectorCloseBtn}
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
          <div className="gm-insp-tabs" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={inspectorTab === "context"}
              className={`gm-insp-tab ${inspectorTab === "context" ? "active" : ""}`}
              onClick={() => onTabChange("context")}
            >
              <Layers size={12} />
              <span>{t.sessiongraph.inspectorTabContext}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={inspectorTab === "files"}
              className={`gm-insp-tab ${inspectorTab === "files" ? "active" : ""}`}
              onClick={() => onTabChange("files")}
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
              aria-selected={inspectorTab === "lineage"}
              className={`gm-insp-tab ${inspectorTab === "lineage" ? "active" : ""}`}
              onClick={() => onTabChange("lineage")}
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
                  onClick={onJumpToAnchor}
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
                        disabled={inspectorLoading}
                        onClick={() => onRefetch({ turns: n })}
                      >
                        ±{n}
                      </button>
                    ))}
                  </div>
                )}
              </div>

              <div className="gm-valves-right">
                <div className="gm-mini-seg" title={t.sessiongraph.budgetLabel}>
                  {BUDGET_OPTIONS.map((opt) => (
                    <button
                      key={opt.value}
                      type="button"
                      className={`gm-mini-seg-btn mono ${
                        budgetChars === opt.value ? "active" : ""
                      }`}
                      disabled={inspectorLoading}
                      onClick={() => onRefetch({ maxChars: opt.value })}
                    >
                      {opt.value === 0 ? t.sessiongraph.budgetUnlimited : opt.label}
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
                  disabled={inspectorLoading || inspectorLoadingMore || inspectorLoadingEarlier}
                  onChange={() => onRefetch({ foldTools: !inspectorFoldTools })}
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
                    <div className="gm-budget-track">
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
      </div>

      <div className="gm-inspector-scroll" ref={inspectorScrollRef}>
        {inspectorTab === "files" ? (
          sessionFilesLoading ? (
            <div className="gm-feed-loading">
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
                      {fmt(t.sessiongraph.touchedCountBadge, { count: file.count })}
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
            <div className="gm-feed-loading">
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
        ) : inspectorLoading && !inspectorData ? (
          <div className="gm-feed-loading">
            <RefreshCw size={14} className="spin" />
            <span>{t.sessiongraph.loadingWindow}</span>
          </div>
        ) : inspectorError && !inspectorData ? (
          renderInspectorAlert(inspectorError)
        ) : inspectorData ? (
          <>
            {inspectorContinuationError && renderInspectorAlert(inspectorContinuationError)}
            {inspectorError && (
              renderInspectorAlert(inspectorError)
            )}

            {/* Upward L3 Pagination */}
            {inspectorData.prevSeq != null && (
              <div className="gm-inspector-top-pager">
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={!online || inspectorLoading || inspectorLoadingEarlier}
                  onClick={onLoadEarlier}
                >
                  {inspectorLoadingEarlier ? (
                    <RefreshCw size={12} className="spin" />
                  ) : (
                    <ChevronUp size={12} />
                  )}
                  <span>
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
                {inspectorData.entries.map((entry) => {
                  const entryKey = inspectorRowKey(selected.rowKey, entry);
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
                                {fmt(t.sessiongraph.foldedBadge, {
                                  chars: entry.originalChars ?? entry.text.length,
                                })}
                              </span>
                            </div>

                            <button
                              type="button"
                              className="btn btn-sm gm-expand-btn"
                              disabled={!online || Boolean(evState?.loading)}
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
                              {evState.loading ? (
                                <div className="gm-feed-loading">
                                  <RefreshCw size={12} className="spin" />
                                  <span>{t.sessiongraph.loadingEvent}</span>
                                </div>
                              ) : evState.error ? (
                                <div className="gm-inspector-error">
                                  <span>{evState.error}</span>
                                  <button
                                    type="button"
                                    className="btn btn-sm"
                                    disabled={!online}
                                    onClick={() => onToggleRawEvent(entryKey, eventSeq, true)}
                                  >
                                    <RefreshCw size={12} />
                                    <span>{t.app.retry}</span>
                                  </button>
                                </div>
                              ) : evState.event ? (
                                <>
                                  <div className="gm-raw-head mono">
                                    <span>{`${evState.event.type} · seq #${evState.event.seq}`}</span>
                                    <button
                                      type="button"
                                      className={`gm-id-btn mono ${
                                        copiedKey === copyEvKey ? "copied" : ""
                                      }`}
                                      onClick={() =>
                                        onCopyText(
                                          copyEvKey,
                                          formatRawEventPayload(evState.event!)
                                        )
                                      }
                                    >
                                      {copiedKey === copyEvKey ? (
                                        <Check size={11} />
                                      ) : (
                                        <Copy size={11} />
                                      )}
                                      <span>
                                        {copiedKey === copyEvKey
                                          ? t.sessiongraph.copiedBadge
                                          : t.sessiongraph.copyRawBtn}
                                      </span>
                                    </button>
                                  </div>
                                  <pre className="gm-raw-pre mono">
                                    {formatRawEventPayload(evState.event)}
                                  </pre>
                                </>
                              ) : null}
                            </div>
                          )}
                        </div>
                      ) : isToolLike ? (
                        <div className="gm-msg-text mono">{entry.text}</div>
                      ) : (
                        <MarkdownLite
                          text={entry.text}
                          highlightTerms={highlightTerms}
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
                  disabled={!online || inspectorLoading || inspectorLoadingMore}
                  onClick={onLoadMore}
                >
                  {inspectorLoadingMore ? (
                    <RefreshCw size={12} className="spin" />
                  ) : (
                    <ChevronDown size={12} />
                  )}
                  <span>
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
