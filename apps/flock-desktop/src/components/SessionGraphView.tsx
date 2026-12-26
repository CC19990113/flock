import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  FileCode2,
  FileText,
  FolderGit2,
  History,
  Layers,
  RefreshCw,
  Search,
  Terminal,
  X,
} from "lucide-react";
import { formatDateTime } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { SelectDropdown, type DropdownOption } from "./Dropdown";
import type { RemoteHubSummary, SessionGraphHit, SessionGraphRawEvent, SessionGraphSource } from "../types";
import { IndexPanel, useIndexInfo, useQueryMessages, useQueryWorkspace } from "../features/sessiongraph/query/view";
import type { ResultRow } from "../features/sessiongraph/query/model";

const ENTRY_KIND_TONE: Record<string, string> = {
  user: "blue",
  assistant: "green",
  tool: "amber",
  tool_result: "purple",
  title: "slate",
  session_link: "teal",
};

function formatRawEventPayload(ev: SessionGraphRawEvent): string {
  const payload =
    ev.data !== undefined ? ev.data : ev.record !== undefined ? ev.record : ev;
  if (typeof payload === "string") {
    return payload;
  }
  try {
    return JSON.stringify(payload, null, 2);
  } catch {
    return String(payload);
  }
}

interface SessionGraphViewProps {
  online: boolean;
  syncing?: boolean;
  onOpenWizard?: () => void;
  remoteHubs?: RemoteHubSummary[];
}

const SOURCE_TONE: Record<string, string> = {
  dsh: "accent",
  antigravity: "green",
  chatgpt: "blue",
  codex: "blue",
  claude: "amber",
  claude_code: "amber",
  grok: "teal",
  grok_build: "teal",
  cursor: "teal",
  codebuddy: "teal",
  codebuddy_cn: "teal",
  zcode: "purple",
  qoder: "green",
  qodercli: "green",
  kimi: "blue",
  kimi_code: "blue",
  flock_rooms: "slate",
};

const SOURCES: SessionGraphSource[] = [
  "dsh",
  "antigravity",
  "chatgpt",
  "claude",
  "grok",
  "codebuddy",
  "zcode",
  "qoder",
  "kimi",
  "flock_rooms",
];

function renderHighlightedSnippet(text: string): React.ReactNode {
  const parts = text.split(/(\[[^\[\]]+\])/g);
  return parts.map((part, idx) => {
    if (part.startsWith("[") && part.endsWith("]") && part.length > 2) {
      return (
        <mark key={idx} className="sg-highlight">
          {part.slice(1, -1)}
        </mark>
      );
    }
    return <React.Fragment key={idx}>{part}</React.Fragment>;
  });
}

export const SessionGraphView: React.FC<SessionGraphViewProps> = ({
  online,
  syncing,
  onOpenWizard,
  remoteHubs = [],
}) => {
  const { t, resolvedLocale } = usePreferences();

  // Rollback keeps the legacy card layout and shares the guarded query path.
  const { m, errorText } = useQueryMessages();
  const info = useIndexInfo(online, syncing);
  const { state, dispatch, draft, change, select, submit, listRef } = useQueryWorkspace(online, info.report);
  const { query, mode: searchMode, node: nodeFilter, source: sourceFilter = "", workspace: workspaceFilter = "" } = draft;
  const { list: { data: results, pending, error }, preview } = state;
  const searching = Boolean(pending);
  const rows = results?.rows ?? [];
  const recallCards = results?.pageBudget ? rows.flatMap(({ item }) => "chunkIdx" in item ? [item] : []) : null;
  const hits: SessionGraphHit[] | null = results && !recallCards ? rows.flatMap<SessionGraphHit>(({ item }) => {
    if ("seq" in item) return [item];
    if ("chunkIdx" in item) return [];
    const snippet = item.title || item.sessionId;
    return [{ ...item, time: item.lastAt || item.createdAt, kind: "title", seq: 0, snippet, length: snippet.length }];
  }) : null;
  const totalHits = results?.total ?? rows.length;
  const truncated = results?.truncated;
  const recallTotalChars = results?.pageBudget?.totalChars ?? 0;
  const recallEstimatedTokens = results?.pageBudget?.estimatedTokens ?? 0;
  const recallDegraded = results?.degraded;
  const lastQueryLabel = query.trim() || "*";
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const handleCopySessionId = async (key: string, sessionId: string) => {
    let copied = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(sessionId);
        copied = true;
      }
    } catch {
      // Fall back to textarea copy below
    }
    if (!copied) {
      try {
        const ta = document.createElement("textarea");
        ta.value = sessionId;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        copied = document.execCommand("copy");
        document.body.removeChild(ta);
      } catch {
        copied = false;
      }
    }
    if (copied) {
      setCopiedKey(key);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedKey(null);
        copyTimerRef.current = null;
      }, 1800);
    }
  };

  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    if (!searching) submit();
  };

  const sourceLabel = (src: string): string => {
    const map = t.sessiongraph.sources as Record<string, string>;
    if (src in map) {
      return map[src];
    }
    return src;
  };

  const entryKindLabel = (kind: string): string => {
    const map = t.sessiongraph.entryKinds as Record<string, string>;
    if (kind in map) {
      return map[kind];
    }
    return kind;
  };

  const renderWindowSection = (target: ResultRow) => {
    const winState = preview?.row.key === target.key ? preview : null;
    const isOpen = Boolean(winState);
    const data = winState?.data ?? null;
    const loadingMore = winState?.pending?.request.start_seq != null;
    const windowStart =
      data?.window?.startSeq ??
      (data && data.entries.length > 0 ? data.entries[0].seq : target.startSeq);
    const windowEnd =
      data?.window?.endSeq ??
      (data && data.entries.length > 0
        ? data.entries[data.entries.length - 1].seq
        : target.endSeq);

    return (
      <>
        <div className="sg-card-actions">
          <button
            type="button"
            className={`btn btn-sm sg-window-toggle-btn ${isOpen ? "active" : ""}`}
            disabled={!isOpen && (!online || searching)}
            aria-expanded={isOpen}
            onClick={() => select(isOpen ? null : target.key)}
          >
            {isOpen ? <ChevronUp size={13} /> : <ChevronDown size={13} />}
            <span>
              {isOpen
                ? t.sessiongraph.closeWindowBtn
                : t.sessiongraph.expandWindowBtn}
            </span>
          </button>
        </div>

        {isOpen && winState && (
          <div className="sg-window-panel">
            <div className="sg-window-bar">
              <div className="sg-window-bar-left">
                <span className="sg-window-title mono">
                  {fmt(t.sessiongraph.windowHeader, {
                    start: windowStart,
                    end: windowEnd,
                  })}
                </span>
                {data && (
                  <span
                    className="sg-window-budget mono"
                    title={t.sessiongraph.budgetLabel}
                  >
                    {fmt(t.sessiongraph.budgetUsage, {
                      used: data.usedChars,
                      budget: data.budgetChars,
                    })}
                  </span>
                )}
                {data?.truncated && (
                  <span className="pill amber">
                    {t.sessiongraph.budgetTruncatedBadge}
                  </span>
                )}
              </div>

              <label className="sg-fold-toggle">
                <input
                  type="checkbox"
                  checked={winState.foldTools}
                  disabled={!online || Boolean(winState.pending) || !target.node}
                  onChange={() => select(target.key, !winState.foldTools)}
                />
                <span>{t.sessiongraph.foldToolsLabel}</span>
              </label>
            </div>

            {winState.pending && !data ? (
              <div className="sg-window-loading">
                <RefreshCw size={13} className="spin" />
                <span>{t.sessiongraph.loadingWindow}</span>
              </div>
            ) : winState.error && !data ? (
              <div className="sg-window-error">
                <span>{errorText(winState.error)}</span>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={!online || !target.node}
                  onClick={() => select(target.key, winState.foldTools)}
                >
                  <RefreshCw size={12} />
                  <span>{t.app.retry}</span>
                </button>
              </div>
            ) : data ? (
              <>
                {winState.error && (
                  <div className="sg-window-error">
                    <span>{m.stale} {errorText(winState.error)}</span>
                  </div>
                )}

                {data.entries.length === 0 ? (
                  <div className="sg-window-empty">{t.sessiongraph.windowEmpty}</div>
                ) : (
                  <div className="sg-window-entries">
                    {data.entries.map((entry, idx) => {
                      const entryKey = `${entry.seq}:${idx}`;
                      const isAnchored =
                        entry.seq >= target.startSeq &&
                        entry.seq <= target.endSeq;
                      const kindTone = ENTRY_KIND_TONE[entry.kind] ?? "slate";
                      const eventSeq = entry.eventSeq ?? entry.seq;
                      const evState = winState.event?.seq === eventSeq ? winState.event : null;
                      const summary = entry.toolSummary;
                      const hasSummaryDetails = Boolean(
                        summary?.toolName ||
                          summary?.path ||
                          summary?.status ||
                          summary?.exitCode != null ||
                          summary?.errorHint
                      );

                      return (
                        <div
                          key={entryKey}
                          className={`sg-window-entry ${isAnchored ? "anchored" : ""}`}
                        >
                          <div className="sg-window-entry-head">
                            <div className="sg-window-entry-meta">
                              <span className={`pill ${kindTone}`}>
                                {entryKindLabel(entry.kind)}
                              </span>
                              <span className="sg-window-seq mono">{`seq #${entry.seq}`}</span>
                              {typeof entry.turn === "number" && (
                                <span className="sg-window-turn mono">{`T${entry.turn}`}</span>
                              )}
                              {isAnchored && (
                                <span className="sg-window-anchor-tag">
                                  {t.sessiongraph.anchorLabel}
                                </span>
                              )}
                            </div>
                            <span className="sg-hit-time mono">
                              {formatDateTime(entry.time, resolvedLocale)}
                            </span>
                          </div>

                          {entry.folded ? (
                            <div className="sg-folded-block">
                              <div className="sg-folded-tool-bar">
                                <div className="sg-folded-tool-info">
                                  <Terminal size={12} style={{ flexShrink: 0 }} />
                                  {summary?.toolName && (
                                    <span className="sg-folded-tool-name mono">
                                      {summary.toolName}
                                    </span>
                                  )}
                                  {summary?.path && (
                                    <span
                                      className="sg-folded-tool-path mono"
                                      title={summary.path}
                                    >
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
                                    <span className="sg-folded-meta-chip mono">
                                      {fmt(t.sessiongraph.toolExitCodeLabel, {
                                        code: summary.exitCode,
                                      })}
                                    </span>
                                  )}
                                  <span className="sg-folded-meta-chip mono">
                                    {fmt(t.sessiongraph.foldedBadge, {
                                      chars: entry.originalChars ?? entry.text.length,
                                    })}
                                  </span>
                                </div>

                                <button
                                  type="button"
                                  className="btn btn-sm sg-expand-event-btn"
                                  aria-expanded={Boolean(evState)}
                                  disabled={!evState && (!online || Boolean(winState.pending))}
                                  onClick={() => dispatch(evState
                                    ? { type: "closeEvent" }
                                    : { type: "openEvent", seq: eventSeq })}
                                >
                                  {evState ? (
                                    <ChevronUp size={12} />
                                  ) : (
                                    <ChevronDown size={12} />
                                  )}
                                  <span>
                                    {evState
                                      ? t.sessiongraph.collapseToolBtn
                                      : t.sessiongraph.expandToolBtn}
                                  </span>
                                </button>
                              </div>

                              {summary?.errorHint ? (
                                <div className="sg-folded-error-hint mono">
                                  {summary.errorHint}
                                </div>
                              ) : !hasSummaryDetails ? (
                                <div className="sg-window-entry-text sg-folded-fallback mono">
                                  {entry.text}
                                </div>
                              ) : null}

                              {evState && (
                                <div className="sg-event-detail">
                                  {evState.pending ? (
                                    <div className="sg-window-loading">
                                      <RefreshCw size={12} className="spin" />
                                      <span>{t.sessiongraph.loadingEvent}</span>
                                    </div>
                                  ) : evState.error ? (
                                    <div className="sg-window-error">
                                      <span>{errorText(evState.error)}</span>
                                      <button
                                        type="button"
                                        className="btn btn-sm"
                                        disabled={!online}
                                        onClick={() => dispatch({ type: "openEvent", seq: eventSeq })}
                                      >
                                        <RefreshCw size={12} />
                                        <span>{t.app.retry}</span>
                                      </button>
                                    </div>
                                  ) : evState.data?.event ? (
                                    <>
                                      <div className="sg-event-detail-head mono">
                                        <span>{evState.data?.event.type}</span>
                                        <span>{`seq #${evState.data?.event.seq}`}</span>
                                      </div>
                                      <pre className="sg-event-pre mono">
                                        {formatRawEventPayload(evState.data?.event)}
                                      </pre>
                                    </>
                                  ) : null}
                                </div>
                              )}
                            </div>
                          ) : (
                            <div
                              className={`sg-window-entry-text ${
                                entry.kind === "tool" ||
                                entry.kind === "tool_result"
                                  ? "mono"
                                  : ""
                              }`}
                            >
                              {entry.text}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}

                {data.truncated && data.nextSeq != null && (
                  <div className="sg-window-footer">
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={!online || Boolean(winState.pending)}
                      onClick={() => dispatch({ type: "morePreview" })}
                    >
                      {loadingMore && (
                        <RefreshCw size={12} className="spin" />
                      )}
                      <span>
                        {loadingMore
                          ? t.sessiongraph.loadingMoreBtn
                          : t.sessiongraph.loadMoreBtn}
                      </span>
                    </button>
                  </div>
                )}
              </>
            ) : null}
          </div>
        )}
      </>
    );
  };

  const sourceOptions: DropdownOption[] = useMemo(
    () => [
      { value: "", label: t.sessiongraph.sourceAll },
      ...SOURCES.map((src) => ({
        value: src,
        label: t.sessiongraph.sources[src],
      })),
    ],
    [t.sessiongraph.sourceAll, t.sessiongraph.sources]
  );

  const nodeOptions: DropdownOption[] = useMemo(
    () => [
      { value: "local", label: t.sessiongraph.nodeLocal },
      { value: "all", label: t.sessiongraph.nodeAll },
      ...remoteHubs
        .filter((h) => h.enabled)
        .map((h) => ({
          value: h.id,
          label: `${h.display_name} (${h.peer_prefix})`,
        })),
    ],
    [remoteHubs, t.sessiongraph.nodeAll, t.sessiongraph.nodeLocal]
  );

  const hasResults = hits !== null || recallCards !== null;

  return (
    <div className="page-scroll" ref={listRef}>
      {/* Search & Index Controls Card */}
      <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        <IndexPanel online={online} syncing={syncing} info={info} onOpenWizard={onOpenWizard} />

        <form
          onSubmit={handleSubmit}
          style={{
            display: "flex",
            flexWrap: "wrap",
            gap: 8,
            alignItems: "center",
          }}
        >
          <div style={{ position: "relative", flex: "2 1 200px", minWidth: 0 }}>
            <Search
              size={14}
              style={{
                position: "absolute",
                left: 10,
                top: "50%",
                transform: "translateY(-50%)",
                color: "var(--text-muted)",
                pointerEvents: "none",
              }}
            />
            <input
              type="text"
              className="input"
              style={{ width: "100%", paddingLeft: 32 }}
              placeholder={t.sessiongraph.searchPlaceholder}
              value={query}
              aria-label={m.query}
              onChange={(e) => change({ query: e.target.value })}
            />
          </div>

          <div
            className="sg-mode-toggle"
            role="group"
            aria-label={t.sessiongraph.modeLabel}
          >
            <button
              type="button"
              className={`sg-mode-btn ${searchMode === "recall" ? "active" : ""}`}
              aria-pressed={searchMode === "recall"}
              title={t.sessiongraph.modeRecallHint}
              onClick={() => change({ mode: "recall" })}
            >
              <Layers size={13} />
              <span>{t.sessiongraph.modeRecall}</span>
            </button>
            <button
              type="button"
              className={`sg-mode-btn ${searchMode === "search" ? "active" : ""}`}
              aria-pressed={searchMode === "search"}
              title={t.sessiongraph.modeSearchHint}
              onClick={() => change({ mode: "search" })}
            >
              <FileText size={13} />
              <span>{t.sessiongraph.modeSearch}</span>
            </button>
          </div>

          <SelectDropdown
            value={sourceFilter}
            options={sourceOptions}
            onChange={source => change({ source })}
            ariaLabel={t.sessiongraph.sourceLabel}
            minWidth={146}
          />

          {(remoteHubs.length > 0 || nodeFilter !== "local") && (
            <SelectDropdown
              value={nodeFilter}
              options={nodeOptions}
              onChange={node => change({ node })}
              ariaLabel={t.sessiongraph.nodeLabel}
              minWidth={160}
            />
          )}

          <input
            type="text"
            list="sg-workspaces-list"
            className="input"
            style={{ flex: "1 1 190px" }}
            placeholder={t.sessiongraph.workspacePlaceholder}
            value={workspaceFilter}
            aria-label={m.workspace}
            onChange={(e) => change({ workspace: e.target.value })}
          />
          <datalist id="sg-workspaces-list">
            {info.workspaces.map((path) => (
              <option key={path} value={path} />
            ))}
          </datalist>

          <button
            type="submit"
            className="btn btn-primary"
            disabled={!online || searching}
          >
            <Search size={14} />
            {searching ? t.sessiongraph.searching : t.sessiongraph.searchBtn}
          </button>

          {hasResults && (
            <button
              type="button"
              className="btn"
              aria-label={m.reset}
              onClick={() => change(null)}
            >
              <X size={14} />
            </button>
          )}
        </form>

        {error && <div role="alert">{results && m.stale} {errorText(error)}</div>}
        {results && results.remoteErrors.length > 0 && (
          <div role="status" className="sg-remote-warning">
            {fmt(m.partial, { count: results.remoteErrors.length })} · {results.remoteErrors
              .map(err => (err.displayName || err.hubId) + " · " + err.error).join(" · ")}
          </div>
        )}
      </section>

      {/* Results List */}
      {!hasResults ? (
        <section className="card">
          <div className="empty-state">
            {searching ? (
              <RefreshCw size={24} className="spin" />
            ) : (
              <History size={26} />
            )}
            <div style={{ fontWeight: 650, color: "var(--text-primary)" }}>
              {searching
                ? t.sessiongraph.searching
                : t.sessiongraph.emptyPromptTitle}
            </div>
            {!searching && (
              <div style={{ maxWidth: 480 }}>{t.sessiongraph.emptyPromptDesc}</div>
            )}
          </div>
        </section>
      ) : recallCards !== null ? (
        <section
          className={`card ${searching ? "sg-results-refreshing" : ""}`}
          aria-busy={searching}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <div className="sg-results-head">
            <div className="sg-results-title-row">
              <span style={{ fontWeight: 650 }}>
                {fmt(t.sessiongraph.resultsHeading, {
                  count: recallCards.length,
                  total: totalHits,
                })}
              </span>
              <span className="sg-recall-meta">
                {fmt(t.sessiongraph.recallMeta, {
                  cards: recallCards.length,
                  tokens: recallEstimatedTokens,
                  chars: recallTotalChars,
                })}
              </span>
              {recallDegraded && (
                <span className="pill amber">{t.sessiongraph.degradedBadge}</span>
              )}
            </div>
            {truncated && (
              <span className="pill slate">{t.sessiongraph.truncatedNote}</span>
            )}
          </div>

          {recallCards.length === 0 ? (
            <div className="empty-state" style={{ padding: "28px 12px" }}>
              {fmt(t.sessiongraph.noResults, { query: lastQueryLabel })}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              {recallCards.map((card, index) => {
                const tone = SOURCE_TONE[card.source] ?? "slate";
                const rowKey = rows[index].key;
                const isCopied = copiedKey === rowKey;
                const titleText = card.title || t.sessiongraph.untitledSession;
                const files = Array.isArray(card.files) ? card.files : [];
                const visibleFiles = files.slice(0, 4);
                const extraFilesCount = Math.max(0, files.length - 4);
                const scoreTitle = `BM25: ${
                  card.matchSignals?.bm25Rank != null
                    ? `#${card.matchSignals.bm25Rank}`
                    : "-"
                } · Vec: ${
                  card.matchSignals?.vecScore != null
                    ? card.matchSignals.vecScore.toFixed(3)
                    : "-"
                }`;

                return (
                  <article key={rowKey} className="sg-hit-card sg-recall-card">
                    <div className="sg-hit-head">
                      <div className="sg-hit-title-group">
                        <span className={`pill ${tone}`}>{sourceLabel(card.source)}</span>
                        {card.nodeName && card.nodeId !== "local" && (
                          <span className="pill teal">
                            {card.nodeName}
                            {card.peerPrefix ? ` (${card.peerPrefix})` : ""}
                          </span>
                        )}
                        <span className="sg-hit-title" title={titleText}>
                          {titleText}
                        </span>
                      </div>
                      <div className="sg-recall-head-right">
                        <span className="sg-score-badge mono" title={scoreTitle}>
                          {fmt(t.sessiongraph.scoreLabel, {
                            score: card.score.toFixed(4),
                          })}
                        </span>
                        <span className="sg-hit-time mono">
                          {formatDateTime(card.time, resolvedLocale)}
                        </span>
                      </div>
                    </div>

                    <div className="sg-recall-meta-row">
                      <button
                        type="button"
                        className={`sg-session-copy-btn ${isCopied ? "copied" : ""}`}
                        title={t.sessiongraph.copySessionTooltip}
                        onClick={() => void handleCopySessionId(rowKey, card.sessionId)}
                      >
                        {isCopied ? <Check size={12} /> : <Copy size={12} />}
                        <span className="sg-session-copy-id">{card.sessionId}</span>
                        {isCopied && (
                          <span className="sg-session-copy-badge">
                            · {t.sessiongraph.copiedBadge}
                          </span>
                        )}
                      </button>

                      <span
                        className="sg-anchor-badge mono"
                        title={t.sessiongraph.anchorLabel}
                      >
                        {`seq ${card.startSeq}..${card.endSeq}`}
                      </span>
                      <span className="sg-anchor-badge mono">
                        {`chunk #${card.chunkIdx}`}
                      </span>
                      {typeof card.startTurn === "number" &&
                        typeof card.endTurn === "number" && (
                          <span className="sg-anchor-badge subtle mono">
                            {fmt(t.sessiongraph.anchorTurnRange, {
                              start: card.startTurn,
                              end: card.endTurn,
                            })}
                          </span>
                        )}
                    </div>

                    <div className="sg-recall-digest">{card.digest}</div>

                    {files.length > 0 && (
                      <div className="sg-recall-files">
                        <span className="sg-recall-files-label">
                          {t.sessiongraph.filesLabel}
                        </span>
                        {visibleFiles.map((filePath) => (
                          <span
                            key={filePath}
                            className="sg-file-chip mono"
                            title={filePath}
                          >
                            <FileCode2 size={11} style={{ flexShrink: 0 }} />
                            <span className="sg-file-chip-text">{filePath}</span>
                          </span>
                        ))}
                        {extraFilesCount > 0 && (
                          <span
                            className="sg-file-chip sg-file-chip-more mono"
                            title={files.slice(4).join("\n")}
                          >
                            +{extraFilesCount}
                          </span>
                        )}
                      </div>
                    )}

                    {card.workspace && (
                      <div className="sg-hit-workspace mono" title={card.workspace}>
                        <FolderGit2 size={12} style={{ flexShrink: 0 }} />
                        <span className="sg-hit-workspace-text">
                          {card.workspace}
                        </span>
                      </div>
                    )}

                    {renderWindowSection(rows[index])}
                  </article>
                );
              })}
            </div>
          )}
        </section>
      ) : (
        <section
          className={`card ${searching ? "sg-results-refreshing" : ""}`}
          aria-busy={searching}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          <div className="sg-results-head">
            <span style={{ fontWeight: 650 }}>
              {fmt(t.sessiongraph.resultsHeading, {
                count: hits?.length ?? 0,
                total: totalHits,
              })}
            </span>
            {truncated && (
              <span className="pill slate">{t.sessiongraph.truncatedNote}</span>
            )}
          </div>

          {!hits || hits.length === 0 ? (
            <div className="empty-state" style={{ padding: "28px 12px" }}>
              {fmt(t.sessiongraph.noResults, { query: lastQueryLabel })}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              {hits.map((hit, index) => {
                const tone = SOURCE_TONE[hit.source] ?? "slate";
                const rowKey = rows[index].key;
                const isCopied = copiedKey === rowKey;
                const titleText = hit.title || t.sessiongraph.untitledSession;
                return (
                  <article key={rowKey} className="sg-hit-card">
                    <div className="sg-hit-head">
                      <div className="sg-hit-title-group">
                        <span className={`pill ${tone}`}>{sourceLabel(hit.source)}</span>
                        {hit.nodeName && hit.nodeId !== "local" && (
                          <span className="pill teal">
                            {hit.nodeName}
                            {hit.peerPrefix ? ` (${hit.peerPrefix})` : ""}
                          </span>
                        )}
                        <span className="sg-hit-title" title={titleText}>
                          {titleText}
                        </span>
                      </div>
                      <span className="sg-hit-time mono">
                        {formatDateTime(hit.time, resolvedLocale)}
                      </span>
                    </div>

                    <div className="sg-session-row">
                      <button
                        type="button"
                        className={`sg-session-copy-btn ${isCopied ? "copied" : ""}`}
                        title={t.sessiongraph.copySessionTooltip}
                        onClick={() => void handleCopySessionId(rowKey, hit.sessionId)}
                      >
                        {isCopied ? <Check size={12} /> : <Copy size={12} />}
                        <span className="sg-session-copy-id">{hit.sessionId}</span>
                        {isCopied && (
                          <span className="sg-session-copy-badge">
                            · {t.sessiongraph.copiedBadge}
                          </span>
                        )}
                      </button>
                    </div>

                    <div className="sg-hit-snippet">
                      {renderHighlightedSnippet(hit.snippet)}
                    </div>

                    {hit.workspace && (
                      <div className="sg-hit-workspace mono" title={hit.workspace}>
                        <FolderGit2 size={12} style={{ flexShrink: 0 }} />
                        <span className="sg-hit-workspace-text">
                          {hit.workspace}
                        </span>
                      </div>
                    )}

                    {renderWindowSection(rows[index])}
                  </article>
                );
              })}
            </div>
          )}
        </section>
      )}
      {results?.nextOffset != null && <button type="button" className="btn"
        disabled={!online || searching} onClick={() => dispatch({ type: "nextPage" })}>{m.more}</button>}
    </div>
  );
};
