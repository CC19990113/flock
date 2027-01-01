import React from "react";
import {
  AlertTriangle,
  Brain,
  Check,
  Clock,
  Copy,
  FileCode2,
  FolderGit2,
  RefreshCw,
  Send,
  SlidersHorizontal,
  Sparkles,
} from "lucide-react";
import { formatDateTime } from "../../api";
import { formatCounts } from "../../formatCounts";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { guardButtonActivation } from "../ui/keyboard";
import { UiTooltip } from "../ui/Tooltip";
import { cn } from "@/lib/utils";
import type {
  SessionGraphHit,
  SessionGraphRecallCard,
  SessionGraphRemoteError,
  SessionGraphSourceStat,
  SessionGraphStatusResponse,
  SessionGraphTimelineSession,
  SessionGraphWorkspaceStat,
} from "../../types";
import { feedKey, validFile, type FeedPage } from "../../features/sessiongraph/query/model/feed";
import { MemoryWarnings } from "./MemoryDashboard";
import { hasRenderableScoreBreakdown, RetrievalBadge, ScoreBreakdownPill } from "./MemoryRetrievalBadges";
import { HighlightedSnippet } from "./MarkdownLite";
import {
  buildCardDigestMarkdown,
  entryKindBadgeClass,
  isRealFilePath,
  parseDigestSegments,
  resolveTargetNode,
  shortBaseName,
  sourceBadgeClass,
  sourceDotClass,
  type SearchMode,
  type SelectedTarget,
  type ShareMemoryPayload,
} from "./memoryUtils";

interface MemoryFeedProps {
  online: boolean;
  status: SessionGraphStatusResponse | null;
  searchMode: SearchMode;
  activeQuery: string;
  sourceFilter: string;
  workspaceFilter: string;
  recentSearches: string[];
  sourceStats: SessionGraphSourceStat[];
  totalSourceSessions: number;
  topWorkspaces: SessionGraphWorkspaceStat[];
  feed?: FeedPage;
  errorMsg: string | null;
  continuationError: string | null;
  onRetry: () => void;
  onReindex?: () => void;
  indexBusy?: boolean;
  onRetryNode: (error: SessionGraphRemoteError) => void;
  searching: boolean;
  loadingMoreResults: boolean;
  selected: SelectedTarget | null;
  copiedKey: string | null;
  onOpenWizard?: () => void;
  onQuickQuery: (sample: string, mode: SearchMode) => void;
  onClearHistory: () => void;
  onSourceChange: (src: string) => void;
  onWorkspaceChange: (ws: string) => void;
  onSelectRecent: (sess: SessionGraphTimelineSession) => void;
  onSelectRecallCard: (card: SessionGraphRecallCard, rowKey: string) => void;
  onSelectHit: (hit: SessionGraphHit, rowKey: string) => void;
  onSelectSessionById: (sessionId: string, node: string | undefined, rowKey: string) => void;
  onLoadMoreResults: () => void;
  onTraceFile: (filePath: string) => void;
  onCopyText: (key: string, value: string) => void;
  onShareMemory: (payload: ShareMemoryPayload) => void;
  sourceLabel: (src: string) => string;
  entryKindLabel: (kind: string) => string;
}

const iconActionBtn =
  "inline-flex size-6 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";

const idBtnClass = (copied: boolean) =>
  cn(
    "gm-id-btn inline-flex h-6 cursor-pointer items-center gap-1 rounded-md px-1.5 font-mono text-[11px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring",
    copied
      ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
      : "bg-secondary/70 text-muted-foreground hover:bg-secondary hover:text-foreground"
  );

const digestKindStyle: Record<string, string> = {
  intent: "bg-blue-500/12 text-blue-700 dark:bg-blue-400/18 dark:text-blue-200",
  answer: "bg-emerald-500/12 text-emerald-800 dark:bg-emerald-400/18 dark:text-emerald-200",
  error: "bg-red-500/12 text-red-700 dark:bg-red-400/18 dark:text-red-200",
  files: "bg-violet-500/12 text-violet-700 dark:bg-violet-400/18 dark:text-violet-200",
};

export const MemoryFeed: React.FC<MemoryFeedProps> = ({
  online,
  status,
  searchMode,
  activeQuery,
  sourceFilter,
  workspaceFilter,
  recentSearches,
  sourceStats,
  totalSourceSessions,
  topWorkspaces,
  feed,
  errorMsg,
  continuationError,
  onRetry,
  onReindex,
  indexBusy,
  onRetryNode,
  searching,
  loadingMoreResults,
  selected,
  copiedKey,
  onOpenWizard,
  onQuickQuery,
  onClearHistory,
  onSourceChange,
  onWorkspaceChange,
  onSelectRecent,
  onSelectRecallCard,
  onSelectHit,
  onSelectSessionById,
  onLoadMoreResults,
  onTraceFile,
  onCopyText,
  onShareMemory,
  sourceLabel,
  entryKindLabel,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const locale = resolvedLocale === "zh-CN" ? "zh" : "en";
  const isTouchedMode = searchMode === "touched";
  const isQueryMode = activeQuery.length > 0 || isTouchedMode;

  const recentSessions = feed?.sessions ?? [];
  const visibleRecallCards = feed?.cards ?? [];
  const visibleHits = (feed?.hits ?? []).filter(hit => typeof hit?.snippet === "string");
  const visibleTouchedFiles = React.useMemo(
    () => (feed?.files ?? []).filter(file => validFile(file) && isRealFilePath(file.path)),
    [feed?.files]
  );
  const { vectorUsed, vectorCount, vectorStatus, degradedReason } = feed ?? {};
  const totalHits = feed?.total ?? 0;
  const truncated = feed?.nextOffset != null || feed?.status === "clipped";
  const stalled = feed?.status === "cursor-stalled" || feed?.status === "identity-uncertain";
  const partial =
    stalled ||
    !!feed?.unavailableNodes.length ||
    !!feed?.remoteErrors.length ||
    !!continuationError ||
    !!feed?.degraded ||
    !!degradedReason;
  const ready = online && !errorMsg && !searching && status?.indexed;

  const cardSurface = (isSelected: boolean) =>
    cn(
      "group relative flex cursor-pointer flex-col gap-2 rounded-xl border border-transparent bg-secondary/40 px-3.5 py-3 text-left transition-all",
      "hover:bg-secondary/70",
      isSelected && "border-primary/45 bg-primary/8 shadow-xs dark:bg-primary/14"
    );

  return (
    <section
      className={cn(
        "gm-feed-pane flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-3.5 sm:p-4 transition-opacity",
        searching && "opacity-75"
      )}
      aria-busy={searching || loadingMoreResults}
      onKeyDownCapture={guardButtonActivation}
    >
      {ready && (
        <MemoryWarnings
          warnings={
            vectorUsed !== true && degradedReason && searchMode === "recall" && isQueryMode
              ? { remoteErrors: feed?.remoteErrors, unavailableNodes: feed?.unavailableNodes }
              : feed
          }
          busy={loadingMoreResults}
          onRetryNode={onRetryNode}
        />
      )}
      {ready && continuationError && (
        <div
          className="rounded-lg bg-destructive/12 px-3 py-2 text-xs wrap-anywhere text-destructive dark:bg-destructive/18 dark:text-red-200"
          role="alert"
        >
          {continuationError}
        </div>
      )}

      {!online ? (
        <div
          className="m-auto flex max-w-sm flex-col items-center gap-2.5 rounded-xl bg-secondary/40 p-8 text-center"
          role="status"
        >
          <div className="inline-flex size-11 items-center justify-center rounded-xl bg-primary/12 text-primary dark:bg-primary/20 dark:text-indigo-300">
            <Brain size={22} />
          </div>
          <div className="text-sm font-semibold text-foreground">
            {resolvedLocale === "zh-CN" ? "离线" : "Offline"}
          </div>
          <p className="text-xs text-muted-foreground">
            {resolvedLocale === "zh-CN"
              ? "离线时无法请求会话图谱。"
              : "Session graph requests are unavailable while offline."}
          </p>
        </div>
      ) : errorMsg ? (
        <div
          className="m-auto flex w-full min-w-0 max-w-md flex-col items-center gap-3 rounded-xl bg-secondary/40 p-7 text-center"
          role="alert"
        >
          <div className="inline-flex size-11 items-center justify-center rounded-xl bg-destructive/12 text-destructive dark:bg-destructive/20 dark:text-red-300">
            <AlertTriangle size={22} />
          </div>
          <div className="text-sm font-semibold text-foreground">
            {resolvedLocale === "zh-CN" ? "无法加载记忆" : "Unable to load memory"}
          </div>
          <div className="w-full rounded-lg bg-destructive/10 px-3 py-2 text-xs wrap-anywhere text-destructive dark:bg-destructive/18 dark:text-red-200">
            {errorMsg}
          </div>
          <Button type="button" variant="outline" size="sm" onClick={onRetry}>
            {t.app.retry}
          </Button>
        </div>
      ) : !status || searching || (status.indexed && !feed) ? (
        <div
          className="flex items-center justify-center gap-2 rounded-xl bg-secondary/35 p-8 text-xs text-muted-foreground"
          role="status"
        >
          <RefreshCw size={14} className="animate-spin" />
          <span>{t.sessiongraph.searching}</span>
        </div>
      ) : !status.indexed ? (
        <div className="m-auto flex max-w-md flex-col items-center gap-3 rounded-xl bg-secondary/40 p-8 text-center">
          <div className="inline-flex size-12 items-center justify-center rounded-xl bg-primary/12 text-primary dark:bg-primary/20 dark:text-indigo-300">
            <Brain size={24} />
          </div>
          <div className="text-sm font-semibold text-foreground">
            {status.needsRebuild ? t.sessiongraph.rebuildRequired : t.sessiongraph.emptyPromptTitle}
          </div>
          <p className="text-xs text-muted-foreground">
            {status.needsRebuild
              ? (onReindex ? t.sessiongraph.rebuildHint : t.sessiongraph.rebuildRemoteHint)
              : t.sessiongraph.statsNotIndexed}
          </p>
          {status.needsRebuild && onReindex && (
            <Button type="button" disabled={indexBusy} onClick={onReindex}>
              <RefreshCw size={14} aria-hidden />
              {indexBusy ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            </Button>
          )}
          {onOpenWizard && (!status.needsRebuild || onReindex) && (
            <Button type="button" disabled={!online} onClick={onOpenWizard}>
              <SlidersHorizontal size={14} />
              <span>{t.sessiongraph.notIndexedCta}</span>
            </Button>
          )}
        </div>
      ) : !isQueryMode ? (
        <div className="flex flex-col gap-4">
          {/* Quick Recall + Recent Searches */}
          <div className="flex flex-col gap-2.5 rounded-xl bg-secondary/35 p-3">
            <div className="flex flex-wrap items-center gap-2">
              <span className="inline-flex shrink-0 items-center gap-1.5 text-[11px] font-semibold text-muted-foreground">
                <Sparkles size={12} className="text-primary" />
                {t.sessiongraph.quickQueriesLabel}
              </span>
              <div className="flex flex-wrap gap-1.5">
                {t.sessiongraph.quickQueries.map((sample) => (
                  <button
                    key={sample}
                    type="button"
                    className="inline-flex cursor-pointer items-center rounded-full bg-card px-2.5 py-1 text-[11px] font-medium text-foreground shadow-xs transition-colors hover:bg-primary/12 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring dark:hover:text-indigo-200"
                    onClick={() => onQuickQuery(sample, "recall")}
                  >
                    {sample}
                  </button>
                ))}
              </div>
            </div>
            {recentSearches.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 border-t border-border/60 pt-2">
                <span className="inline-flex shrink-0 items-center gap-1.5 text-[11px] font-semibold text-muted-foreground">
                  <Clock size={12} />
                  {t.sessiongraph.recentSearchesLabel}
                </span>
                <div className="flex flex-wrap items-center gap-1.5">
                  {recentSearches.map((term) => (
                    <button
                      key={term}
                      type="button"
                      className="inline-flex cursor-pointer items-center rounded-full bg-secondary px-2.5 py-0.5 text-[11px] text-secondary-foreground transition-colors hover:bg-card hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                      onClick={() => onQuickQuery(term, searchMode)}
                    >
                      {term}
                    </button>
                  ))}
                  <button
                    type="button"
                    className="cursor-pointer px-1.5 text-[11px] text-muted-foreground underline-offset-2 transition-colors hover:text-foreground hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    onClick={onClearHistory}
                  >
                    {t.sessiongraph.clearHistoryBtn}
                  </button>
                </div>
              </div>
            )}
          </div>

          {/* Source Quick Filter Strip */}
          {sourceStats.length > 0 && (
            <div className="flex flex-wrap gap-1.5" role="group" aria-label={t.sessiongraph.sourceLabel}>
              <button
                type="button"
                className={cn(
                  "inline-flex cursor-pointer items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring",
                  sourceFilter === ""
                    ? "bg-primary text-primary-foreground shadow-xs"
                    : "bg-secondary/60 text-secondary-foreground hover:bg-secondary"
                )}
                aria-pressed={sourceFilter === ""}
                onClick={() => onSourceChange("")}
              >
                <span>{t.sessiongraph.sourceChipAll}</span>
                <span className="font-mono text-[10px] opacity-85">{totalSourceSessions}</span>
              </button>
              {sourceStats.map((st) => {
                const active = sourceFilter === st.source;
                return (
                  <button
                    key={st.source}
                    type="button"
                    className={cn(
                      "inline-flex cursor-pointer items-center gap-1.5 rounded-full px-2.5 py-1 text-[11px] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring",
                      active
                        ? "bg-primary text-primary-foreground shadow-xs"
                        : "bg-secondary/60 text-secondary-foreground hover:bg-secondary"
                    )}
                    aria-pressed={active}
                    onClick={() => onSourceChange(active ? "" : st.source)}
                  >
                    <span
                      className={cn(
                        "size-2 shrink-0 rounded-full",
                        active ? "bg-primary-foreground" : sourceDotClass(st.source)
                      )}
                    />
                    <span title={sourceLabel(st.source)}>{sourceLabel(st.source)}</span>
                    <span className="font-mono text-[10px] opacity-85">{st.sessions}</span>
                  </button>
                );
              })}
            </div>
          )}

          {/* Active Workspaces Matrix */}
          {topWorkspaces.length > 0 && (
            <div className="flex flex-col gap-2">
              <div className="flex items-center justify-between">
                <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-foreground">
                  <FolderGit2 size={13} className="text-muted-foreground" />
                  {t.sessiongraph.activeWorkspacesTitle}
                </span>
              </div>
              <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-2">
                {topWorkspaces.map((ws) => {
                  const active = workspaceFilter === ws.workspace;
                  return (
                    <button
                      key={ws.workspace}
                      type="button"
                      className={cn(
                        "flex cursor-pointer items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring",
                        active
                          ? "bg-primary/14 text-foreground ring-1 ring-inset ring-primary/40"
                          : "bg-secondary/40 text-foreground hover:bg-secondary/75"
                      )}
                      title={ws.workspace}
                      aria-pressed={active}
                      onClick={() => onWorkspaceChange(active ? "" : ws.workspace)}
                    >
                      <span className="truncate text-xs font-medium">{shortBaseName(ws.workspace)}</span>
                      <span className="shrink-0 font-mono text-[10px] text-muted-foreground tabular-nums">
                        {ws.sessions} · {formatDateTime(ws.lastAt, resolvedLocale)}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {/* Recent Cross-Harness Memories */}
          <div className="flex flex-col gap-2">
            <div className="flex items-center justify-between gap-2">
              <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-foreground">
                <Brain size={13} className="text-muted-foreground" />
                {t.sessiongraph.recentMemoriesTitle}
              </span>
              <span className="font-mono text-[11px] text-muted-foreground tabular-nums" role="status">
                {formatCounts(t.sessiongraph.recentMemoriesCount, { count: recentSessions.length })}
                {truncated ? "+" : ""}
              </span>
            </div>

            {recentSessions.length === 0 ? (
              !partial && (
                <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
                  {fmt(t.sessiongraph.noResults, { query: sourceFilter || workspaceFilter || "*" })}
                </div>
              )
            ) : (
              <div className="gm-card-list flex flex-col gap-2">
                {recentSessions.map((sess) => {
                  const rowKey = feedKey(sess);
                  const isSelected = selected?.rowKey === rowKey;
                  const isCopied = copiedKey === rowKey;
                  return (
                    <article
                      key={rowKey}
                      className={cn("gm-recent-card", cardSurface(isSelected))}
                      onClick={() => onSelectRecent(sess)}
                    >
                      <div className="flex items-start justify-between gap-2">
                        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                          <Badge className={cn("text-[10px]", sourceBadgeClass(sess.source))} title={sourceLabel(sess.source)}>
                            {sourceLabel(sess.source)}
                          </Badge>
                          {sess.nodeName && (
                            <Badge variant="secondary" className="text-[10px]" title={sess.nodeName}>
                              {sess.nodeName}
                            </Badge>
                          )}
                          <button
                            type="button"
                            className="gm-card-title cursor-pointer truncate bg-transparent text-left text-[13px] font-semibold text-foreground transition-colors outline-none hover:text-primary focus-visible:underline dark:hover:text-indigo-300"
                            data-memory-row={rowKey}
                            aria-current={isSelected}
                          >
                            {sess.title || t.sessiongraph.untitledSession}
                          </button>
                        </div>
                        <span className="shrink-0 font-mono text-[10px] text-muted-foreground tabular-nums">
                          {formatDateTime(sess.lastAt || sess.createdAt, resolvedLocale)}
                        </span>
                      </div>
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground">
                          {sess.workspace && (
                            <span
                              className="inline-flex items-center gap-1 font-mono"
                              title={sess.workspace}
                            >
                              <FolderGit2 size={11} />
                              <span>{shortBaseName(sess.workspace)}</span>
                            </span>
                          )}
                          <span className="font-mono tabular-nums">
                            {formatCounts(t.sessiongraph.recentSessionMeta, {
                              turns: sess.turns,
                              entries: sess.entries,
                            })}
                          </span>
                        </div>
                        <div className="flex items-center gap-1">
                          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                            <button
                              type="button"
                              className={cn("gm-card-share-btn", iconActionBtn)}
                              aria-label={t.sessiongraph.sendToCollabBtn}
                              onClick={(e) => {
                                e.stopPropagation();
                                e.currentTarget.focus({ preventScroll: true });
                                onShareMemory({
                                  title: sess.title || t.sessiongraph.untitledSession,
                                  source: sess.source,
                                  sessionId: sess.sessionId,
                                  workspace: sess.workspace,
                                  digestText: [
                                    `**${sess.title || t.sessiongraph.untitledSession}**`,
                                    `- source: \`${sess.source}\` · session \`${sess.sessionId}\``,
                                    sess.workspace ? `- workspace: \`${sess.workspace}\`` : "",
                                    `- ${formatCounts(t.sessiongraph.recentSessionMeta, {
                                      turns: sess.turns,
                                      entries: sess.entries,
                                    })}`,
                                  ]
                                    .filter(Boolean)
                                    .join("\n"),
                                });
                              }}
                            >
                              <Send size={11} />
                            </button>
                          </UiTooltip>
                          <button
                            type="button"
                            className={idBtnClass(isCopied)}
                            aria-label={t.sessiongraph.copySessionTooltip}
                            title={t.sessiongraph.copySessionTooltip}
                            onClick={(e) => {
                              e.stopPropagation();
                              onCopyText(rowKey, sess.sessionId);
                            }}
                          >
                            {isCopied ? <Check size={11} /> : <Copy size={11} />}
                            <span>{sess.sessionId.slice(0, 12)}</span>
                          </button>
                        </div>
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      ) : isTouchedMode ? (
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-xs font-semibold text-foreground" role="status">
                {formatCounts(t.sessiongraph.resultsHeading, {
                  count: visibleTouchedFiles.length,
                  total: totalHits,
                })}
              </span>
              <span className="text-[11px] text-muted-foreground">{t.sessiongraph.touchedFilterTip}</span>
            </div>
            {truncated && <Badge variant="secondary">{t.sessiongraph.truncatedNote}</Badge>}
          </div>

          {visibleTouchedFiles.length === 0 ? (
            !partial && (
              <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
                {t.sessiongraph.touchedEmpty}
              </div>
            )
          ) : (
            <div className="gm-card-list flex flex-col gap-2">
              {visibleTouchedFiles.map((file) => (
                <article
                  key={feedKey(file)}
                  className="flex flex-col gap-2 rounded-xl border-l-2 border-l-violet-500/70 bg-secondary/40 px-3.5 py-3"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <FileCode2 size={14} className="shrink-0 text-violet-600 dark:text-violet-300" />
                      <span className="truncate font-mono text-[13px] font-semibold text-foreground" title={file.path}>
                        {shortBaseName(file.path)}
                      </span>
                    </div>
                    <div className="flex shrink-0 items-center gap-2">
                      {file.nodeName && <Badge variant="secondary">{file.nodeName}</Badge>}
                      <Badge variant="secondary" className="font-mono text-[10px]">
                        {formatCounts(t.sessiongraph.touchedCountBadge, { count: file.count })}
                      </Badge>
                      <span className="font-mono text-[10px] text-muted-foreground tabular-nums">
                        {formatDateTime(file.lastAt, resolvedLocale)}
                      </span>
                    </div>
                  </div>
                  <div className="truncate font-mono text-[11px] text-muted-foreground" title={file.path}>
                    {file.path}
                  </div>
                  {file.tools.length > 0 && (
                    <div className="flex flex-wrap gap-1">
                      {file.tools.map((tool) => (
                        <span
                          key={tool}
                          className="rounded-md bg-secondary px-1.5 py-0.5 font-mono text-[10px] text-secondary-foreground"
                        >
                          {tool}
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                    <span className="text-[11px] font-medium text-muted-foreground">
                      {t.sessiongraph.touchedSessionsLabel}
                    </span>
                    {file.sessionIds.slice(0, 6).map((sid) => (
                      <button
                        key={sid}
                        type="button"
                        className={idBtnClass(false)}
                        data-memory-row={`${feedKey(file)}:${sid}`}
                        onClick={() => onSelectSessionById(sid, resolveTargetNode(file, ""), `${feedKey(file)}:${sid}`)}
                      >
                        <span>{sid.slice(0, 12)}</span>
                      </button>
                    ))}
                    {file.sessionIds.length > 6 && (
                      <span className="font-mono text-[10px] text-muted-foreground">
                        +{file.sessionIds.length - 6}
                      </span>
                    )}
                  </div>
                </article>
              ))}
            </div>
          )}
        </div>
      ) : searchMode === "recall" ? (
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-xs font-semibold text-foreground" role="status">
                {formatCounts(t.sessiongraph.resultsHeading, {
                  count: visibleRecallCards.length,
                  total: totalHits,
                })}
              </span>
              <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
                {formatCounts(t.sessiongraph.recallMeta, {
                  cards: visibleRecallCards.length,
                  tokens: feed?.estimatedTokens ?? 0,
                  chars: feed?.totalChars ?? 0,
                })}
              </span>
              {feed?.retrieval ? <RetrievalBadge retrieval={feed.retrieval} /> : (
                <UiTooltip content={vectorUsed === true ? t.sessiongraph.modeRecallHint : degradedReason || vectorStatus || "BM25"}>
                  <Badge
                    variant={vectorUsed === true ? "default" : "secondary"}
                    className={cn(
                      "font-mono text-[10px]",
                      vectorUsed === true && "bg-indigo-500/14 text-indigo-700 dark:bg-indigo-400/20 dark:text-indigo-200"
                    )}
                  >
                    {vectorUsed === true
                      ? (resolvedLocale === "zh-CN" ? "混合检索 · 512d RRF" : "Hybrid · 512d RRF")
                      : degradedReason || vectorStatus
                        ? `BM25 · ${degradedReason || vectorStatus}`
                        : "BM25"}
                    {vectorUsed === true && typeof vectorCount === "number" ? ` (${vectorCount})` : ""}
                  </Badge>
                </UiTooltip>
              )}
            </div>
            {truncated && <Badge variant="secondary">{t.sessiongraph.truncatedNote}</Badge>}
          </div>

          {visibleRecallCards.length === 0 ? (
            !partial && (
              <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
                {fmt(t.sessiongraph.noResults, { query: activeQuery })}
              </div>
            )
          ) : (
            <div className="gm-card-list flex flex-col gap-2">
              {visibleRecallCards.map((card) => {
                const rowKey = feedKey(card);
                const isSelected = selected?.rowKey === rowKey;
                const isCopied = copiedKey === rowKey;
                const files = (Array.isArray(card.files) ? card.files : []).filter(isRealFilePath);
                const visibleFiles = files.slice(0, 4);
                const extraFiles = Math.max(0, files.length - 4);
                const segments = parseDigestSegments(card.digest).filter(
                  (seg) => !(seg.kind === "files" && files.length > 0)
                );
                const bm25Rank = Number.isFinite(card.matchSignals?.bm25Rank) ? card.matchSignals?.bm25Rank : null;
                const vecScore = Number.isFinite(card.matchSignals?.vecScore) ? card.matchSignals?.vecScore : null;
                const exactAnd = Boolean(card.matchSignals?.exactAnd);
                const termCoverage =
                  typeof card.matchSignals?.termCoverage === "number" && Number.isFinite(card.matchSignals.termCoverage)
                    ? Math.round(card.matchSignals.termCoverage * 100)
                    : null;
                const hasScoreBreakdown = hasRenderableScoreBreakdown(card.score_breakdown);

                return (
                  <article
                    key={rowKey}
                    className={cn("gm-recall-card", cardSurface(isSelected))}
                    onClick={() => onSelectRecallCard(card, rowKey)}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                        <Badge className={cn("text-[10px]", sourceBadgeClass(card.source))} title={sourceLabel(card.source)}>
                          {sourceLabel(card.source)}
                        </Badge>
                        {card.nodeName && card.nodeId !== "local" && (
                          <Badge
                            className="border-transparent bg-teal-500/12 text-[10px] text-teal-800 dark:bg-teal-400/18 dark:text-teal-200"
                            title={card.nodeName}
                          >
                            {card.nodeName}
                            {card.peerPrefix ? ` (${card.peerPrefix})` : ""}
                          </Badge>
                        )}
                        <button
                          type="button"
                          className="gm-card-title cursor-pointer truncate bg-transparent text-left text-[13px] font-semibold text-foreground transition-colors outline-none hover:text-primary focus-visible:underline dark:hover:text-indigo-300"
                          data-memory-row={rowKey}
                          aria-current={isSelected}
                        >
                          {card.title || t.sessiongraph.untitledSession}
                        </button>
                      </div>
                      <div className="flex shrink-0 items-center gap-2">
                        <span className="inline-flex items-center rounded-md bg-secondary px-1.5 py-0.5 font-mono text-[10px] font-medium text-foreground tabular-nums">
                          <span className="gm-score-pill mono">
                            {Number.isFinite(card.score) ? card.score.toFixed(4) : "—"}
                          </span>
                        </span>
                        <span className="font-mono text-[10px] text-muted-foreground tabular-nums">
                          {formatDateTime(card.time, resolvedLocale)}
                        </span>
                      </div>
                    </div>

                    <ScoreBreakdownPill score={card.score_breakdown} locale={locale} />
                    <div className="flex flex-col gap-1.5 text-xs leading-relaxed">
                      {segments.length > 0 ? (
                        segments.map((seg, i) =>
                          seg.kind === "plain" ? (
                            <div key={i} className="text-foreground/90 break-words">
                              {seg.text}
                            </div>
                          ) : (
                            <div key={i} className="flex items-start gap-2">
                              <span
                                className={cn(
                                  "mt-0.5 shrink-0 rounded-md px-1.5 py-0.5 text-[10px] font-semibold",
                                  digestKindStyle[seg.kind] ?? "bg-secondary text-secondary-foreground"
                                )}
                              >
                                {seg.kind === "intent"
                                  ? t.sessiongraph.digestIntentTag
                                  : seg.kind === "answer"
                                    ? t.sessiongraph.digestAnswerTag
                                    : seg.kind === "error"
                                      ? t.sessiongraph.digestErrorTag
                                      : t.sessiongraph.digestFilesTag}
                              </span>
                              <span className="min-w-0 flex-1 text-foreground/90 break-words">
                                {seg.text}
                              </span>
                            </div>
                          )
                        )
                      ) : (
                        <div className="text-foreground/90 break-words">{card.digest}</div>
                      )}
                    </div>

                    {files.length > 0 && (
                      <div className="flex flex-wrap gap-1">
                        {visibleFiles.map((filePath) => (
                          <button
                            key={filePath}
                            type="button"
                            className="gm-file-chip inline-flex max-w-[200px] cursor-pointer items-center gap-1 rounded-md bg-secondary/80 px-2 py-0.5 font-mono text-[10px] text-secondary-foreground transition-colors hover:bg-primary/14 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring dark:hover:text-indigo-200"
                            title={`${filePath}\n${t.sessiongraph.touchedFilterTip}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              onTraceFile(filePath);
                            }}
                          >
                            <FileCode2 size={10} className="shrink-0" />
                            <span className="truncate">{shortBaseName(filePath)}</span>
                          </button>
                        ))}
                        {extraFiles > 0 && (
                          <span
                            className="inline-flex items-center rounded-md bg-secondary/60 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground"
                            title={files.slice(4).join("\n")}
                          >
                            +{extraFiles}
                          </span>
                        )}
                      </div>
                    )}

                    <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                      <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
                        <span className="rounded-md bg-secondary/80 px-1.5 py-0.5 font-mono text-muted-foreground">
                          {`seq ${card.startSeq}..${card.endSeq}`}
                        </span>
                        {!hasScoreBreakdown && exactAnd && (
                          <UiTooltip content={t.sessiongraph.signalExactAndTooltip}>
                            <span className="rounded-md bg-emerald-500/14 px-1.5 py-0.5 font-medium text-emerald-800 dark:bg-emerald-400/18 dark:text-emerald-200">
                              {t.sessiongraph.signalExactAnd}
                            </span>
                          </UiTooltip>
                        )}
                        {!hasScoreBreakdown && termCoverage !== null && termCoverage > 0 && !exactAnd && (
                          <UiTooltip
                            content={fmt(t.sessiongraph.signalCoverageTooltip, {
                              pct: termCoverage,
                            })}
                          >
                            <span className="rounded-md bg-blue-500/12 px-1.5 py-0.5 font-mono text-blue-700 dark:bg-blue-400/18 dark:text-blue-200">
                              {fmt(t.sessiongraph.signalCoverage, { pct: termCoverage })}
                            </span>
                          </UiTooltip>
                        )}
                        {!hasScoreBreakdown && bm25Rank != null && (
                          <UiTooltip
                            content={fmt(t.sessiongraph.signalBm25Tooltip, {
                              rank: bm25Rank,
                            })}
                          >
                            <span className="rounded-md bg-secondary px-1.5 py-0.5 font-mono text-secondary-foreground">
                              {`${t.sessiongraph.signalBm25} #${bm25Rank}`}
                            </span>
                          </UiTooltip>
                        )}
                        {!hasScoreBreakdown && vecScore != null && (
                          <UiTooltip
                            content={fmt(t.sessiongraph.signalVecTooltip, {
                              score: vecScore.toFixed(2),
                            })}
                          >
                            <span className="rounded-md bg-indigo-500/12 px-1.5 py-0.5 font-mono text-indigo-700 dark:bg-indigo-400/18 dark:text-indigo-200">
                              {`${t.sessiongraph.signalVec} ${vecScore.toFixed(2)}`}
                            </span>
                          </UiTooltip>
                        )}
                        {card.workspace && (
                          <span className="inline-flex items-center gap-1 font-mono text-muted-foreground" title={card.workspace}>
                            <FolderGit2 size={10} />
                            <span>{shortBaseName(card.workspace)}</span>
                          </span>
                        )}
                      </div>
                      <div className="flex items-center gap-1">
                        <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                          <button
                            type="button"
                            className={cn("gm-card-share-btn", iconActionBtn)}
                            aria-label={t.sessiongraph.sendToCollabBtn}
                            onClick={(e) => {
                              e.stopPropagation();
                              e.currentTarget.focus({ preventScroll: true });
                              onShareMemory({
                                title: card.title || t.sessiongraph.untitledSession,
                                source: card.source,
                                sessionId: card.sessionId,
                                workspace: card.workspace,
                                seqRange: `seq ${card.startSeq}..${card.endSeq}`,
                                digestText: buildCardDigestMarkdown(card),
                              });
                            }}
                          >
                            <Send size={11} />
                          </button>
                        </UiTooltip>
                        <button
                          type="button"
                          className={idBtnClass(isCopied)}
                          aria-label={t.sessiongraph.copySessionTooltip}
                          title={t.sessiongraph.copySessionTooltip}
                          onClick={(e) => {
                            e.stopPropagation();
                            onCopyText(rowKey, card.sessionId);
                          }}
                        >
                          {isCopied ? <Check size={11} /> : <Copy size={11} />}
                          <span>{card.sessionId.slice(0, 12)}</span>
                        </button>
                      </div>
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </div>
      ) : (
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-xs font-semibold text-foreground" role="status">
              {formatCounts(t.sessiongraph.resultsHeading, {
                count: visibleHits.length,
                total: totalHits,
              })}
            </span>
            <RetrievalBadge retrieval={feed?.retrieval} />
            {truncated && <Badge variant="secondary">{t.sessiongraph.truncatedNote}</Badge>}
          </div>

          {visibleHits.length === 0 ? (
            !partial && (
              <div className="rounded-xl bg-secondary/35 px-4 py-6 text-center text-xs text-muted-foreground">
                {fmt(t.sessiongraph.noResults, { query: activeQuery })}
              </div>
            )
          ) : (
            <div className="gm-card-list flex flex-col gap-2">
              {visibleHits.map((hit) => {
                const rowKey = feedKey(hit);
                const isSelected = selected?.rowKey === rowKey;
                const isCopied = copiedKey === rowKey;

                return (
                  <article
                    key={rowKey}
                    className={cn("gm-hit-card", cardSurface(isSelected))}
                    onClick={() => onSelectHit(hit, rowKey)}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                        <Badge className={cn("text-[10px]", sourceBadgeClass(hit.source))} title={sourceLabel(hit.source)}>
                          {sourceLabel(hit.source)}
                        </Badge>
                        {hit.nodeName && hit.nodeId !== "local" && (
                          <Badge
                            className="border-transparent bg-teal-500/12 text-[10px] text-teal-800 dark:bg-teal-400/18 dark:text-teal-200"
                            title={hit.nodeName}
                          >
                            {hit.nodeName}
                            {hit.peerPrefix ? ` (${hit.peerPrefix})` : ""}
                          </Badge>
                        )}
                        <button
                          type="button"
                          className="gm-card-title cursor-pointer truncate bg-transparent text-left text-[13px] font-semibold text-foreground transition-colors outline-none hover:text-primary focus-visible:underline dark:hover:text-indigo-300"
                          data-memory-row={rowKey}
                          aria-current={isSelected}
                        >
                          {hit.title || t.sessiongraph.untitledSession}
                        </button>
                      </div>
                      <span className="shrink-0 font-mono text-[10px] text-muted-foreground tabular-nums">
                        {formatDateTime(hit.time, resolvedLocale)}
                      </span>
                    </div>

                    <div className="text-xs leading-relaxed text-foreground/90 break-words [&_mark.sg-highlight]:rounded-xs [&_mark.sg-highlight]:bg-indigo-500/20 [&_mark.sg-highlight]:px-0.5 [&_mark.sg-highlight]:font-medium [&_mark.sg-highlight]:text-indigo-900 dark:[&_mark.sg-highlight]:bg-indigo-400/28 dark:[&_mark.sg-highlight]:text-indigo-100">
                      <HighlightedSnippet text={hit.snippet} />
                    </div>
                    <ScoreBreakdownPill score={hit.score_breakdown} locale={locale} />

                    <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                      <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
                        <span className="rounded-md bg-secondary/80 px-1.5 py-0.5 font-mono text-muted-foreground">
                          {`seq #${hit.seq}`}
                        </span>
                        <Badge className={cn("text-[10px]", entryKindBadgeClass(hit.kind))}>
                          {entryKindLabel(hit.kind)}
                        </Badge>
                        {hit.workspace && (
                          <span className="inline-flex items-center gap-1 font-mono text-muted-foreground" title={hit.workspace}>
                            <FolderGit2 size={10} />
                            <span>{shortBaseName(hit.workspace)}</span>
                          </span>
                        )}
                      </div>
                      <div className="flex items-center gap-1">
                        <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                          <button
                            type="button"
                            className={cn("gm-card-share-btn", iconActionBtn)}
                            aria-label={t.sessiongraph.sendToCollabBtn}
                            onClick={(e) => {
                              e.stopPropagation();
                              e.currentTarget.focus({ preventScroll: true });
                              onShareMemory({
                                title: hit.title || t.sessiongraph.untitledSession,
                                source: hit.source,
                                sessionId: hit.sessionId,
                                workspace: hit.workspace,
                                seqRange: `seq #${hit.seq}`,
                                digestText: [
                                  `**${hit.title || t.sessiongraph.untitledSession}**`,
                                  `- source: \`${hit.source}\` · seq \`#${hit.seq}\` · session \`${hit.sessionId}\``,
                                  hit.workspace ? `- workspace: \`${hit.workspace}\`` : "",
                                  "",
                                  hit.snippet.replace(/\[([^\]]+)\]/g, "**$1**"),
                                ]
                                  .filter(Boolean)
                                  .join("\n"),
                              });
                            }}
                          >
                            <Send size={11} />
                          </button>
                        </UiTooltip>
                        <button
                          type="button"
                          className={idBtnClass(isCopied)}
                          aria-label={t.sessiongraph.copySessionTooltip}
                          title={t.sessiongraph.copySessionTooltip}
                          onClick={(e) => {
                            e.stopPropagation();
                            onCopyText(rowKey, hit.sessionId);
                          }}
                        >
                          {isCopied ? <Check size={11} /> : <Copy size={11} />}
                          <span>{hit.sessionId.slice(0, 12)}</span>
                        </button>
                      </div>
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </div>
      )}

      {ready && stalled && (
        <div
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          role="status"
        >
          <span>
            {feed.status === "identity-uncertain"
              ? (resolvedLocale === "zh-CN" ? "结果标识不完整，已暂停翻页。" : "Missing result identity. Pagination paused.")
              : (resolvedLocale === "zh-CN" ? "分页游标未前进。" : "Result cursor stalled.")}
          </span>
          <Button type="button" variant="outline" size="sm" disabled={loadingMoreResults} onClick={onLoadMoreResults}>
            {resolvedLocale === "zh-CN" ? "重试本页" : "Retry page"}
          </Button>
        </div>
      )}

      {ready && feed?.nextOffset != null && (
        <div className="flex justify-center pt-1 pb-2">
          <Button type="button" variant="outline" size="sm" disabled={loadingMoreResults} onClick={onLoadMoreResults}>
            {loadingMoreResults && <RefreshCw size={12} className="animate-spin" />}
            <span>
              {loadingMoreResults
                ? t.sessiongraph.loadingMoreBtn
                : isQueryMode
                  ? t.sessiongraph.loadMoreResultsBtn
                  : t.sessiongraph.loadMoreHistoryBtn}
            </span>
          </Button>
        </div>
      )}
    </section>
  );
};
