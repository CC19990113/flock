import React from "react";
import {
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
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { UiTooltip } from "../ui/Tooltip";
import type {
  SessionGraphHit,
  SessionGraphRecallCard,
  SessionGraphRemoteError,
  SessionGraphSourceStat,
  SessionGraphStatusResponse,
  SessionGraphTimelineSession,
  SessionGraphTouchedFile,
  SessionGraphWorkspaceStat,
} from "../../types";
import { HighlightedSnippet } from "./MarkdownLite";
import {
  buildCardDigestMarkdown,
  ENTRY_KIND_TONE,
  isRealFilePath,
  parseDigestSegments,
  shortBaseName,
  SOURCE_COLOR_VAR,
  SOURCE_TONE,
  type SearchMode,
  type SelectedTarget,
  type ShareMemoryPayload,
} from "./memoryUtils";
import { feedRowKey, type FeedPauseReason } from "../../features/sessiongraph/query/model/feed";

interface MemoryFeedProps {
  online: boolean;
  status: SessionGraphStatusResponse | null;
  searchMode: SearchMode;
  activeQuery: string;
  sourceFilter: string;
  nodeFilter: string;
  workspaceFilter: string;
  recentSearches: string[];
  sourceStats: SessionGraphSourceStat[];
  totalSourceSessions: number;
  topWorkspaces: SessionGraphWorkspaceStat[];
  recentSessions: SessionGraphTimelineSession[];
  recentTruncated: boolean;
  loadingRecent: boolean;
  loadingMoreRecent: boolean;
  recentPauseReason: FeedPauseReason | null;
  recallCards: SessionGraphRecallCard[] | null;
  recallTotalChars: number;
  recallEstimatedTokens: number;
  recallDegraded: boolean;
  recallRemoteErrors: SessionGraphRemoteError[];
  hits: SessionGraphHit[] | null;
  touchedFiles: SessionGraphTouchedFile[] | null;
  totalHits: number;
  truncated: boolean;
  searching: boolean;
  loadingMoreResults: boolean;
  resultsPauseReason: FeedPauseReason | null;
  selected: SelectedTarget | null;
  copiedKey: string | null;
  onOpenWizard?: () => void;
  onQuickQuery: (sample: string, mode: SearchMode) => void;
  onClearHistory: () => void;
  onSourceChange: (src: string) => void;
  onWorkspaceChange: (ws: string) => void;
  onSelectRecent: (sess: SessionGraphTimelineSession) => void;
  onLoadMoreRecent: (retry?: boolean) => void;
  onSelectRecallCard: (card: SessionGraphRecallCard, rowKey: string) => void;
  onSelectHit: (hit: SessionGraphHit, rowKey: string) => void;
  onSelectSessionById: (sessionId: string) => void;
  onLoadMoreResults: (retry?: boolean) => void;
  onTraceFile: (filePath: string) => void;
  onCopyText: (key: string, value: string) => void;
  onShareMemory: (payload: ShareMemoryPayload) => void;
  sourceLabel: (src: string) => string;
  entryKindLabel: (kind: string) => string;
}

export const MemoryFeed: React.FC<MemoryFeedProps> = ({
  online,
  status,
  searchMode,
  activeQuery,
  sourceFilter,
  nodeFilter,
  workspaceFilter,
  recentSearches,
  sourceStats,
  totalSourceSessions,
  topWorkspaces,
  recentSessions,
  recentTruncated,
  loadingRecent,
  loadingMoreRecent,
  recentPauseReason,
  recallCards,
  recallTotalChars,
  recallEstimatedTokens,
  recallDegraded,
  recallRemoteErrors,
  hits,
  touchedFiles,
  totalHits,
  truncated,
  searching,
  loadingMoreResults,
  resultsPauseReason,
  selected,
  copiedKey,
  onOpenWizard,
  onQuickQuery,
  onClearHistory,
  onSourceChange,
  onWorkspaceChange,
  onSelectRecent,
  onLoadMoreRecent,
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
  const isTouchedMode = searchMode === "touched";
  const isQueryMode = activeQuery.length > 0 || isTouchedMode;

  const visibleTouchedFiles = React.useMemo(
    () => (touchedFiles ?? []).filter((file) => isRealFilePath(file.path)),
    [touchedFiles]
  );

  const renderFeedPauseNotice = (
    reason: FeedPauseReason | null,
    loading: boolean,
    onRetry: (retry?: boolean) => void,
  ) => {
    if (!reason) return null;
    const message =
      reason === "identity-uncertain"
        ? t.sessiongraph.feedPauseIdentityUncertain
        : t.sessiongraph.feedPauseCursorStalled;
    return (
      <div className="gm-feed-footer" role="status" aria-live="polite">
        <span>{message}</span>
        <button
          type="button"
          className="btn btn-sm"
          disabled={!online || loading}
          onClick={() => onRetry(true)}
        >
          {loading && <RefreshCw size={12} className="spin" />}
          <span>
            {loading ? t.sessiongraph.loadingMoreBtn : t.sessiongraph.retryFeedBtn}
          </span>
        </button>
      </div>
    );
  };

  return (
    <section
      className={`gm-feed-pane ${searching || loadingRecent ? "is-refreshing" : ""}`}
      aria-busy={searching || loadingRecent}
    >
      {!status?.indexed && !isQueryMode ? (
        <div className="gm-empty-card">
          <div className="gm-empty-icon">
            <Brain size={24} />
          </div>
          <div className="gm-empty-title">{t.sessiongraph.emptyPromptTitle}</div>
          <div className="gm-empty-desc">{t.sessiongraph.statsNotIndexed}</div>
          {onOpenWizard && (
            <button
              type="button"
              className="btn btn-primary"
              disabled={!online}
              onClick={onOpenWizard}
            >
              <SlidersHorizontal size={14} />
              <span>{t.sessiongraph.notIndexedCta}</span>
            </button>
          )}
        </div>
      ) : !isQueryMode ? (
        <div className="gm-home-feed">
          {/* Quick Recall + Recent Searches */}
          <div className="gm-quick-card">
            <div className="gm-quick-row">
              <span className="gm-section-label">
                <Sparkles size={12} />
                {t.sessiongraph.quickQueriesLabel}
              </span>
              <div className="gm-quick-pills">
                {t.sessiongraph.quickQueries.map((sample) => (
                  <button
                    key={sample}
                    type="button"
                    className="gm-quick-pill"
                    onClick={() => onQuickQuery(sample, "recall")}
                  >
                    {sample}
                  </button>
                ))}
              </div>
            </div>
            {recentSearches.length > 0 && (
              <div className="gm-quick-row gm-recent-searches-row">
                <span className="gm-section-label">
                  <Clock size={12} />
                  {t.sessiongraph.recentSearchesLabel}
                </span>
                <div className="gm-quick-pills">
                  {recentSearches.map((term) => (
                    <button
                      key={term}
                      type="button"
                      className="gm-quick-pill subtle"
                      onClick={() => onQuickQuery(term, searchMode)}
                    >
                      {term}
                    </button>
                  ))}
                  <button
                    type="button"
                    className="gm-history-clear"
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
            <div className="gm-source-strip">
              <button
                type="button"
                className={`gm-source-chip ${sourceFilter === "" ? "active" : ""}`}
                onClick={() => onSourceChange("")}
              >
                <span>{t.sessiongraph.sourceChipAll}</span>
                <span className="gm-source-chip-count mono">{totalSourceSessions}</span>
              </button>
              {sourceStats.map((st) => {
                const active = sourceFilter === st.source;
                const color = SOURCE_COLOR_VAR[st.source] ?? "var(--text-muted)";
                return (
                  <button
                    key={st.source}
                    type="button"
                    className={`gm-source-chip ${active ? "active" : ""}`}
                    onClick={() => onSourceChange(active ? "" : st.source)}
                  >
                    <span className="gm-source-dot" style={{ background: color }} />
                    <span>{sourceLabel(st.source)}</span>
                    <span className="gm-source-chip-count mono">{st.sessions}</span>
                  </button>
                );
              })}
            </div>
          )}

          {/* Active Workspaces Matrix */}
          {topWorkspaces.length > 0 && (
            <div className="gm-ws-section">
              <div className="gm-section-head">
                <span className="gm-section-label">
                  <FolderGit2 size={12} />
                  {t.sessiongraph.activeWorkspacesTitle}
                </span>
              </div>
              <div className="gm-ws-grid">
                {topWorkspaces.map((ws) => {
                  const active = workspaceFilter === ws.workspace;
                  return (
                    <button
                      key={ws.workspace}
                      type="button"
                      className={`gm-ws-chip ${active ? "active" : ""}`}
                      title={ws.workspace}
                      onClick={() => onWorkspaceChange(active ? "" : ws.workspace)}
                    >
                      <span className="gm-ws-chip-name">{shortBaseName(ws.workspace)}</span>
                      <span className="gm-ws-chip-meta mono">
                        {ws.sessions} · {formatDateTime(ws.lastAt, resolvedLocale)}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {/* Recent Cross-Harness Memories */}
          <div className="gm-recent-section">
            <div className="gm-section-head">
              <span className="gm-section-label">
                <Brain size={12} />
                {t.sessiongraph.recentMemoriesTitle}
              </span>
              <span className="gm-section-count mono">
                {fmt(t.sessiongraph.recentMemoriesCount, { count: recentSessions.length })}
                {recentTruncated ? "+" : ""}
              </span>
            </div>

            {loadingRecent && recentSessions.length === 0 ? (
              <div className="gm-feed-loading">
                <RefreshCw size={14} className="spin" />
                <span>{t.sessiongraph.searching}</span>
              </div>
            ) : recentSessions.length === 0 ? (
              <div className="gm-empty-inline">
                {fmt(t.sessiongraph.noResults, {
                  query: sourceFilter || workspaceFilter || "*",
                })}
              </div>
            ) : (
              <>
                <div className="gm-card-list">
                  {recentSessions.map((sess) => {
                    const rowKey = feedRowKey(sess, nodeFilter);
                    const isSelected = selected?.rowKey === rowKey;
                    const tone = SOURCE_TONE[sess.source] ?? "slate";
                    const accentColor = SOURCE_COLOR_VAR[sess.source] ?? "var(--text-muted)";
                    const isCopied = copiedKey === rowKey;
                    return (
                      <article
                        key={rowKey}
                        role="button"
                        tabIndex={0}
                        className={`gm-card gm-recent-card ${isSelected ? "selected" : ""}`}
                        style={{ "--gm-src-color": accentColor } as React.CSSProperties}
                        onClick={() => onSelectRecent(sess)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            onSelectRecent(sess);
                          }
                        }}
                      >
                        <div className="gm-card-head">
                          <div className="gm-card-title-group">
                            <span className={`pill ${tone}`}>{sourceLabel(sess.source)}</span>
                            <span className="gm-card-title">
                              {sess.title || t.sessiongraph.untitledSession}
                            </span>
                          </div>
                          <span className="gm-card-time mono">
                            {formatDateTime(sess.lastAt || sess.createdAt, resolvedLocale)}
                          </span>
                        </div>
                        <div className="gm-card-foot">
                          <div className="gm-card-foot-left">
                            {sess.workspace && (
                              <span className="gm-ws-tag mono" title={sess.workspace}>
                                <FolderGit2 size={11} />
                                <span>{shortBaseName(sess.workspace)}</span>
                              </span>
                            )}
                            <span className="gm-meta-chip mono">
                              {fmt(t.sessiongraph.recentSessionMeta, {
                                turns: sess.turns,
                                entries: sess.entries,
                              })}
                            </span>
                          </div>
                          <div className="gm-card-actions">
                            <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                              <button
                                type="button"
                                className="gm-card-share-btn"
                                aria-label={t.sessiongraph.sendToCollabBtn}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  onShareMemory({
                                    title: sess.title || t.sessiongraph.untitledSession,
                                    source: sess.source,
                                    sessionId: sess.sessionId,
                                    workspace: sess.workspace,
                                    digestText: [
                                      `**${sess.title || t.sessiongraph.untitledSession}**`,
                                      `- source: \`${sess.source}\` · session \`${sess.sessionId}\``,
                                      sess.workspace ? `- workspace: \`${sess.workspace}\`` : "",
                                      `- ${fmt(t.sessiongraph.recentSessionMeta, {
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
                              className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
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
                {renderFeedPauseNotice(recentPauseReason, loadingMoreRecent, onLoadMoreRecent)}
        {recentTruncated && (
                  <div className="gm-feed-footer">
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={!online || loadingMoreRecent}
                      onClick={() => onLoadMoreRecent(false)}
                    >
                      {loadingMoreRecent && <RefreshCw size={12} className="spin" />}
                      <span>{t.sessiongraph.loadMoreHistoryBtn}</span>
                    </button>
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      ) : isTouchedMode ? (
        <div className="gm-results-wrap">
          <div className="gm-results-bar">
            <div className="gm-results-bar-left">
              <span className="gm-results-title">
                {fmt(t.sessiongraph.resultsHeading, {
                  count: visibleTouchedFiles.length,
                  total: totalHits,
                })}
              </span>
              <span className="gm-meta-chip">{t.sessiongraph.touchedFilterTip}</span>
            </div>
            {truncated && <span className="pill slate">{t.sessiongraph.truncatedNote}</span>}
          </div>

          {visibleTouchedFiles.length === 0 ? (
            <div className="gm-empty-inline">{t.sessiongraph.touchedEmpty}</div>
          ) : (
            <>
              <div className="gm-card-list">
                {visibleTouchedFiles.map((file) => (
                  <article
                    key={feedRowKey(file, nodeFilter)}
                    className="gm-card gm-file-trail-card"
                    style={{ "--gm-src-color": "var(--purple)" } as React.CSSProperties}
                  >
                    <div className="gm-card-head">
                      <div className="gm-card-title-group">
                        <FileCode2 size={14} style={{ color: "var(--purple)", flexShrink: 0 }} />
                        <span className="gm-card-title mono" title={file.path}>
                          {shortBaseName(file.path)}
                        </span>
                      </div>
                      <div className="gm-card-head-right">
                        <span className="gm-meta-chip mono">
                          {fmt(t.sessiongraph.touchedCountBadge, { count: file.count })}
                        </span>
                        <span className="gm-card-time mono">
                          {formatDateTime(file.lastAt, resolvedLocale)}
                        </span>
                      </div>
                    </div>
                    <div className="gm-trail-path mono" title={file.path}>
                      {file.path}
                    </div>
                    {file.tools.length > 0 && (
                      <div className="gm-trail-row">
                        <div className="gm-files-row">
                          {file.tools.map((tool) => (
                            <span key={tool} className="gm-tool-chip mono">
                              {tool}
                            </span>
                          ))}
                        </div>
                      </div>
                    )}
                    <div className="gm-trail-sessions">
                      <span className="gm-digest-tag">{t.sessiongraph.touchedSessionsLabel}</span>
                      {file.sessionIds.slice(0, 6).map((sid) => (
                        <button
                          key={sid}
                          type="button"
                          className="gm-id-btn mono"
                          onClick={() => onSelectSessionById(sid)}
                        >
                          <span>{sid.slice(0, 12)}</span>
                        </button>
                      ))}
                      {file.sessionIds.length > 6 && (
                        <span className="gm-meta-chip mono">+{file.sessionIds.length - 6}</span>
                      )}
                    </div>
                  </article>
                ))}
              </div>
              {renderFeedPauseNotice(resultsPauseReason, loadingMoreResults, onLoadMoreResults)}
        {truncated && (
                <div className="gm-feed-footer">
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!online || loadingMoreResults}
                    onClick={() => onLoadMoreResults(false)}
                  >
                    {loadingMoreResults && <RefreshCw size={12} className="spin" />}
                    <span>
                      {loadingMoreResults
                        ? t.sessiongraph.loadingMoreBtn
                        : t.sessiongraph.loadMoreResultsBtn}
                    </span>
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      ) : recallCards !== null ? (
        <div className="gm-results-wrap">
          <div className="gm-results-bar">
            <div className="gm-results-bar-left">
              <span className="gm-results-title">
                {fmt(t.sessiongraph.resultsHeading, {
                  count: recallCards.length,
                  total: totalHits,
                })}
              </span>
              <span className="gm-token-pill mono">
                {fmt(t.sessiongraph.recallMeta, {
                  cards: recallCards.length,
                  tokens: recallEstimatedTokens,
                  chars: recallTotalChars,
                })}
              </span>
              <UiTooltip content={t.sessiongraph.modeRecallHint}>
                <span className="gm-hybrid-badge mono">
                  {t.sessiongraph.searchModeRecallBadge}
                </span>
              </UiTooltip>
              {recallDegraded && (
                <span className="pill amber">{t.sessiongraph.degradedBadge}</span>
              )}
            </div>
            {truncated && <span className="pill slate">{t.sessiongraph.truncatedNote}</span>}
          </div>

          {recallRemoteErrors.length > 0 && (
            <div className="gm-remote-warn">
              {recallRemoteErrors
                .map((err) => `${err.displayName || err.hubId}: ${err.error}`)
                .join(" · ")}
            </div>
          )}

          {recallCards.length === 0 ? (
            <div className="gm-empty-inline">
              {fmt(t.sessiongraph.noResults, { query: activeQuery })}
            </div>
          ) : (
            <>
              <div className="gm-card-list">
                {recallCards.map((card) => {
                  const rowKey = feedRowKey(card, nodeFilter);
                  const isSelected = selected?.rowKey === rowKey;
                  const tone = SOURCE_TONE[card.source] ?? "slate";
                  const accentColor = SOURCE_COLOR_VAR[card.source] ?? "var(--text-muted)";
                  const isCopied = copiedKey === rowKey;
                  const files = (Array.isArray(card.files) ? card.files : []).filter(isRealFilePath);
                  const visibleFiles = files.slice(0, 4);
                  const extraFiles = Math.max(0, files.length - 4);
                  const segments = parseDigestSegments(card.digest).filter(
                    (seg) => !(seg.kind === "files" && files.length > 0)
                  );
                  const bm25Rank = card.matchSignals?.bm25Rank;
                  const vecScore = card.matchSignals?.vecScore;
                  const exactAnd = Boolean(card.matchSignals?.exactAnd);
                  const termCoverage =
                    typeof card.matchSignals?.termCoverage === "number"
                      ? Math.round(card.matchSignals.termCoverage * 100)
                      : null;

                  return (
                    <article
                      key={rowKey}
                      role="button"
                      tabIndex={0}
                      className={`gm-card gm-recall-card ${isSelected ? "selected" : ""}`}
                      style={{ "--gm-src-color": accentColor } as React.CSSProperties}
                      onClick={() => onSelectRecallCard(card, rowKey)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          onSelectRecallCard(card, rowKey);
                        }
                      }}
                    >
                      <div className="gm-card-head">
                        <div className="gm-card-title-group">
                          <span className={`pill ${tone}`}>{sourceLabel(card.source)}</span>
                          {card.nodeName && card.nodeId !== "local" && (
                            <span className="pill teal">
                              {card.nodeName}
                              {card.peerPrefix ? ` (${card.peerPrefix})` : ""}
                            </span>
                          )}
                          <span className="gm-card-title">
                            {card.title || t.sessiongraph.untitledSession}
                          </span>
                        </div>
                        <div className="gm-card-head-right">
                          <span className="gm-score-pill mono">{card.score.toFixed(4)}</span>
                          <span className="gm-card-time mono">
                            {formatDateTime(card.time, resolvedLocale)}
                          </span>
                        </div>
                      </div>

                      <div className="gm-digest-body">
                        {segments.length > 0 ? (
                          segments.map((seg, i) =>
                            seg.kind === "plain" ? (
                              <div key={i} className="gm-digest-plain">
                                {seg.text}
                              </div>
                            ) : (
                              <div key={i} className={`gm-digest-row kind-${seg.kind}`}>
                                <span className="gm-digest-tag">
                                  {seg.kind === "intent"
                                    ? t.sessiongraph.digestIntentTag
                                    : seg.kind === "answer"
                                      ? t.sessiongraph.digestAnswerTag
                                      : seg.kind === "error"
                                        ? t.sessiongraph.digestErrorTag
                                        : t.sessiongraph.digestFilesTag}
                                </span>
                                <span className="gm-digest-text">{seg.text}</span>
                              </div>
                            )
                          )
                        ) : (
                          <div className="gm-digest-plain">{card.digest}</div>
                        )}
                      </div>

                      {files.length > 0 && (
                        <div className="gm-files-row">
                          {visibleFiles.map((filePath) => (
                            <button
                              key={filePath}
                              type="button"
                              className="gm-file-chip clickable mono"
                              title={`${filePath}\n${t.sessiongraph.touchedFilterTip}`}
                              onClick={(e) => {
                                e.stopPropagation();
                                onTraceFile(filePath);
                              }}
                            >
                              <FileCode2 size={11} style={{ flexShrink: 0 }} />
                              <span className="gm-file-chip-text">
                                {shortBaseName(filePath)}
                              </span>
                            </button>
                          ))}
                          {extraFiles > 0 && (
                            <span
                              className="gm-file-chip gm-file-more mono"
                              title={files.slice(4).join("\n")}
                            >
                              +{extraFiles}
                            </span>
                          )}
                        </div>
                      )}

                      <div className="gm-card-foot">
                        <div className="gm-card-foot-left">
                          <span className="gm-anchor-pill mono">
                            {`seq ${card.startSeq}..${card.endSeq}`}
                          </span>
                          {exactAnd && (
                            <UiTooltip content={t.sessiongraph.signalExactAndTooltip}>
                              <span className="gm-sig-chip exact">
                                {t.sessiongraph.signalExactAnd}
                              </span>
                            </UiTooltip>
                          )}
                          {termCoverage !== null && termCoverage > 0 && !exactAnd && (
                            <UiTooltip
                              content={fmt(t.sessiongraph.signalCoverageTooltip, {
                                pct: termCoverage,
                              })}
                            >
                              <span className="gm-sig-chip cov mono">
                                {fmt(t.sessiongraph.signalCoverage, { pct: termCoverage })}
                              </span>
                            </UiTooltip>
                          )}
                          {bm25Rank != null && (
                            <UiTooltip
                              content={fmt(t.sessiongraph.signalBm25Tooltip, {
                                rank: bm25Rank,
                              })}
                            >
                              <span className="gm-sig-chip bm25 mono">
                                {`${t.sessiongraph.signalBm25} #${bm25Rank}`}
                              </span>
                            </UiTooltip>
                          )}
                          {vecScore != null && (
                            <UiTooltip
                              content={fmt(t.sessiongraph.signalVecTooltip, {
                                score: vecScore.toFixed(2),
                              })}
                            >
                              <span className="gm-sig-chip vec mono">
                                {`${t.sessiongraph.signalVec} ${vecScore.toFixed(2)}`}
                              </span>
                            </UiTooltip>
                          )}
                          {card.workspace && (
                            <span className="gm-ws-tag mono" title={card.workspace}>
                              <FolderGit2 size={11} />
                              <span>{shortBaseName(card.workspace)}</span>
                            </span>
                          )}
                        </div>
                        <div className="gm-card-actions">
                          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                            <button
                              type="button"
                              className="gm-card-share-btn"
                              aria-label={t.sessiongraph.sendToCollabBtn}
                              onClick={(e) => {
                                e.stopPropagation();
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
                            className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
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
              {renderFeedPauseNotice(resultsPauseReason, loadingMoreResults, onLoadMoreResults)}
        {truncated && (
                <div className="gm-feed-footer">
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!online || loadingMoreResults}
                    onClick={() => onLoadMoreResults(false)}
                  >
                    {loadingMoreResults && <RefreshCw size={12} className="spin" />}
                    <span>
                      {loadingMoreResults
                        ? t.sessiongraph.loadingMoreBtn
                        : t.sessiongraph.loadMoreResultsBtn}
                    </span>
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      ) : (
        <div className="gm-results-wrap">
          <div className="gm-results-bar">
            <div className="gm-results-bar-left">
              <span className="gm-results-title">
                {fmt(t.sessiongraph.resultsHeading, {
                  count: hits?.length ?? 0,
                  total: totalHits,
                })}
              </span>
            </div>
            {truncated && <span className="pill slate">{t.sessiongraph.truncatedNote}</span>}
          </div>

          {!hits || hits.length === 0 ? (
            <div className="gm-empty-inline">
              {fmt(t.sessiongraph.noResults, { query: activeQuery })}
            </div>
          ) : (
            <>
              <div className="gm-card-list">
                {hits.map((hit) => {
                  const rowKey = feedRowKey(hit, nodeFilter);
                  const isSelected = selected?.rowKey === rowKey;
                  const tone = SOURCE_TONE[hit.source] ?? "slate";
                  const accentColor = SOURCE_COLOR_VAR[hit.source] ?? "var(--text-muted)";
                  const isCopied = copiedKey === rowKey;

                  return (
                    <article
                      key={rowKey}
                      role="button"
                      tabIndex={0}
                      className={`gm-card gm-hit-card ${isSelected ? "selected" : ""}`}
                      style={{ "--gm-src-color": accentColor } as React.CSSProperties}
                      onClick={() => onSelectHit(hit, rowKey)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          onSelectHit(hit, rowKey);
                        }
                      }}
                    >
                      <div className="gm-card-head">
                        <div className="gm-card-title-group">
                          <span className={`pill ${tone}`}>{sourceLabel(hit.source)}</span>
                          {hit.nodeName && hit.nodeId !== "local" && (
                            <span className="pill teal">
                              {hit.nodeName}
                              {hit.peerPrefix ? ` (${hit.peerPrefix})` : ""}
                            </span>
                          )}
                          <span className="gm-card-title">
                            {hit.title || t.sessiongraph.untitledSession}
                          </span>
                        </div>
                        <span className="gm-card-time mono">
                          {formatDateTime(hit.time, resolvedLocale)}
                        </span>
                      </div>

                      <div className="gm-hit-snippet">
                        <HighlightedSnippet text={hit.snippet} />
                      </div>

                      <div className="gm-card-foot">
                        <div className="gm-card-foot-left">
                          <span className="gm-anchor-pill mono">{`seq #${hit.seq}`}</span>
                          <span className={`pill ${ENTRY_KIND_TONE[hit.kind] ?? "slate"}`}>
                            {entryKindLabel(hit.kind)}
                          </span>
                          {hit.workspace && (
                            <span className="gm-ws-tag mono" title={hit.workspace}>
                              <FolderGit2 size={11} />
                              <span>{shortBaseName(hit.workspace)}</span>
                            </span>
                          )}
                        </div>
                        <div className="gm-card-actions">
                          <UiTooltip content={t.sessiongraph.sendToCollabTooltip}>
                            <button
                              type="button"
                              className="gm-card-share-btn"
                              aria-label={t.sessiongraph.sendToCollabBtn}
                              onClick={(e) => {
                                e.stopPropagation();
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
                            className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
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
              {renderFeedPauseNotice(resultsPauseReason, loadingMoreResults, onLoadMoreResults)}
        {truncated && (
                <div className="gm-feed-footer">
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!online || loadingMoreResults}
                    onClick={() => onLoadMoreResults(false)}
                  >
                    {loadingMoreResults && <RefreshCw size={12} className="spin" />}
                    <span>
                      {loadingMoreResults
                        ? t.sessiongraph.loadingMoreBtn
                        : t.sessiongraph.loadMoreResultsBtn}
                    </span>
                  </button>
                </div>
              )}
            </>
          )}
        </div>
      )}
    </section>
  );
};
