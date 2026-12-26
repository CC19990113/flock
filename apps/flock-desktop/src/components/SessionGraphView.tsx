import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  Database,
  FileCode2,
  FileText,
  FolderGit2,
  History,
  Layers,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Terminal,
  X,
} from "lucide-react";
import { api, formatBytes, formatDateTime } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { SelectDropdown, type DropdownOption } from "./Dropdown";
import type {
  RemoteHubSummary,
  SessionGraphEventResponse,
  SessionGraphHit,
  SessionGraphIndexResponse,
  SessionGraphRawEvent,
  SessionGraphRecallCard,
  SessionGraphRecallResponse,
  SessionGraphRemoteError,
  SessionGraphSearchResponse,
  SessionGraphSessionResponse,
  SessionGraphSource,
  SessionGraphStatusResponse,
  SessionGraphTimelineResponse,
  SessionGraphWorkspaceStat,
  SessionGraphWorkspacesResponse,
} from "../types";

type SearchMode = "recall" | "search";

const DEFAULT_WINDOW_TURNS = 4;
const DEFAULT_WINDOW_MAX_CHARS = 10000;

interface ExpandedEventState {
  open: boolean;
  loading: boolean;
  error: string | null;
  event: SessionGraphRawEvent | null;
}

interface SessionWindowState {
  open: boolean;
  loading: boolean;
  loadingMore: boolean;
  error: string | null;
  foldTools: boolean;
  data: SessionGraphSessionResponse | null;
  expandedEvents: Record<string, ExpandedEventState>;
}

interface WindowTarget {
  rowKey: string;
  sessionId: string;
  aroundSeq: number;
  anchorStartSeq: number;
  anchorEndSeq: number;
  node?: string;
}

const ENTRY_KIND_TONE: Record<string, string> = {
  user: "blue",
  assistant: "green",
  tool: "amber",
  tool_result: "purple",
  title: "slate",
  session_link: "teal",
};

function resolveTargetNode(
  item: { nodeId?: string; peerPrefix?: string },
  nodeFilter: string
): string | undefined {
  if (item.nodeId && item.nodeId.trim()) return item.nodeId.trim();
  if (item.peerPrefix && item.peerPrefix.trim()) return item.peerPrefix.trim();
  const trimmed = nodeFilter.trim();
  if (trimmed && trimmed !== "all") return trimmed;
  return undefined;
}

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

  const [query, setQuery] = useState("");
  const [searchMode, setSearchMode] = useState<SearchMode>("recall");
  const [sourceFilter, setSourceFilter] = useState<string>("");
  const [nodeFilter, setNodeFilter] = useState<string>("local");
  const [workspaceFilter, setWorkspaceFilter] = useState("");

  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [workspaces, setWorkspaces] = useState<SessionGraphWorkspaceStat[]>([]);
  const [hits, setHits] = useState<SessionGraphHit[] | null>(null);
  const [recallCards, setRecallCards] = useState<SessionGraphRecallCard[] | null>(null);
  const [recallTotalChars, setRecallTotalChars] = useState(0);
  const [recallEstimatedTokens, setRecallEstimatedTokens] = useState(0);
  const [recallDegraded, setRecallDegraded] = useState(false);
  const [recallRemoteErrors, setRecallRemoteErrors] = useState<SessionGraphRemoteError[]>([]);
  const [totalHits, setTotalHits] = useState(0);
  const [truncated, setTruncated] = useState(false);
  const [lastQueryLabel, setLastQueryLabel] = useState("");

  const [searching, setSearching] = useState(false);
  const [reindexing, setReindexing] = useState(false);
  const [reindexNotice, setReindexNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [windowStates, setWindowStates] = useState<Record<string, SessionWindowState>>({});
  const copyTimerRef = useRef<number | null>(null);
  const searchGenRef = useRef(0);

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

  const loadMeta = useCallback(async () => {
    if (!online) return;
    try {
      const st = await api.sessionGraphStatus();
      setStatus(st);
      if (st.indexed) {
        const ws = await api.querySessionGraph<SessionGraphWorkspacesResponse>({
          operation: "workspaces",
          limit: 50,
        });
        setWorkspaces(Array.isArray(ws?.workspaces) ? ws.workspaces : []);
      }
    } catch {
      // Status load failure handled gracefully
    }
  }, [online]);

  useEffect(() => {
    void loadMeta();
  }, [loadMeta, syncing]);

  const runSearch = useCallback(
    async (overrideQuery?: string, overrideMode?: SearchMode) => {
      const activeQ = (overrideQuery ?? query).trim();
      const activeMode = overrideMode ?? searchMode;
      const activeSource = sourceFilter.trim() || undefined;
      const activeNode = nodeFilter.trim() || undefined;
      const activeWorkspace = workspaceFilter.trim() || undefined;

      const gen = ++searchGenRef.current;
      setWindowStates({});
      setSearching(true);
      setErrorMsg(null);
      try {
        if (activeQ.length > 0 && activeMode === "recall") {
          const res = await api.querySessionGraph<SessionGraphRecallResponse>({
            operation: "recall",
            query: activeQ,
            source: activeSource,
            node: activeNode,
            workspace: activeWorkspace,
            limit: 20,
          });
          if (searchGenRef.current !== gen) return;
          const cards = Array.isArray(res?.cards) ? res.cards : [];
          setHits(null);
          setRecallCards(cards);
          setRecallTotalChars(typeof res?.totalChars === "number" ? res.totalChars : 0);
          setRecallEstimatedTokens(
            typeof res?.estimatedTokens === "number" ? res.estimatedTokens : 0
          );
          setRecallDegraded(Boolean(res?.degraded));
          setRecallRemoteErrors(
            Array.isArray(res?.remoteErrors) ? res.remoteErrors : []
          );
          setTotalHits(typeof res?.total === "number" ? res.total : cards.length);
          setTruncated(Boolean(res?.truncated));
          setLastQueryLabel(activeQ);
        } else if (activeQ.length > 0) {
          const res = await api.querySessionGraph<SessionGraphSearchResponse>({
            operation: "search",
            query: activeQ,
            source: activeSource,
            node: activeNode,
            workspace: activeWorkspace,
            limit: 40,
            dedupe_by_session: true,
          });
          if (searchGenRef.current !== gen) return;
          setRecallCards(null);
          setRecallTotalChars(0);
          setRecallEstimatedTokens(0);
          setRecallDegraded(false);
          setRecallRemoteErrors([]);
          setHits(Array.isArray(res?.hits) ? res.hits : []);
          setTotalHits(typeof res?.total === "number" ? res.total : 0);
          setTruncated(Boolean(res?.truncated));
          setLastQueryLabel(activeQ);
        } else {
          const res = await api.querySessionGraph<SessionGraphTimelineResponse>({
            operation: "timeline",
            source: activeSource,
            node: activeNode,
            workspace: activeWorkspace,
            limit: 40,
          });
          if (searchGenRef.current !== gen) return;
          const sessions = Array.isArray(res?.sessions) ? res.sessions : [];
          const mapped: SessionGraphHit[] = sessions.map((s) => ({
            sessionId: s.sessionId,
            source: s.source,
            title: s.title,
            workspace: s.workspace,
            time: s.lastAt || s.createdAt,
            kind: "title",
            seq: 0,
            snippet: s.title || s.sessionId,
            length: (s.title || s.sessionId).length,
            nodeId: (s as unknown as { nodeId?: string }).nodeId,
            nodeName: (s as unknown as { nodeName?: string }).nodeName,
            peerPrefix: (s as unknown as { peerPrefix?: string }).peerPrefix,
          }));
          setRecallCards(null);
          setRecallTotalChars(0);
          setRecallEstimatedTokens(0);
          setRecallDegraded(false);
          setRecallRemoteErrors([]);
          setHits(mapped);
          setTotalHits(mapped.length);
          setTruncated(Boolean(res?.truncated));
          setLastQueryLabel(activeSource || activeWorkspace || "*");
        }
      } catch (err) {
        if (searchGenRef.current !== gen) return;
        setErrorMsg(err instanceof Error ? err.message : String(err));
        if (activeQ.length > 0 && activeMode === "recall") {
          setHits(null);
          setRecallCards([]);
        } else {
          setRecallCards(null);
          setHits([]);
        }
        setRecallTotalChars(0);
        setRecallEstimatedTokens(0);
        setRecallDegraded(false);
        setRecallRemoteErrors([]);
        setTotalHits(0);
        setTruncated(false);
      } finally {
        if (searchGenRef.current === gen) {
          setSearching(false);
        }
      }
    },
    [query, searchMode, sourceFilter, nodeFilter, workspaceFilter]
  );

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void runSearch();
  };

  const handleModeChange = (nextMode: SearchMode) => {
    if (nextMode === searchMode) return;
    setSearchMode(nextMode);
    if (query.trim().length > 0 && (hits !== null || recallCards !== null)) {
      void runSearch(undefined, nextMode);
    }
  };

  const handleReindex = async () => {
    if (reindexing) return;
    setReindexing(true);
    setErrorMsg(null);
    setReindexNotice(null);
    try {
      const report = await api.querySessionGraph<SessionGraphIndexResponse>({
        operation: "index",
      });
      setReindexNotice(
        fmt(t.sessiongraph.reindexDone, {
          discovered: report.discovered ?? 0,
          added: report.added ?? 0,
          updated: report.updated ?? 0,
          skipped: report.skipped ?? 0,
          elapsed: report.elapsedMs ?? 0,
        })
      );
      await loadMeta();
      if (hits !== null || recallCards !== null) {
        await runSearch();
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setReindexing(false);
    }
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

  const fetchSessionWindow = useCallback(
    async (target: WindowTarget, foldTools: boolean) => {
      const gen = searchGenRef.current;
      setWindowStates((prev) => ({
        ...prev,
        [target.rowKey]: {
          open: true,
          loading: true,
          loadingMore: false,
          error: null,
          foldTools,
          data: prev[target.rowKey]?.data ?? null,
          expandedEvents: {},
        },
      }));
      try {
        const res = await api.querySessionGraph<SessionGraphSessionResponse>({
          operation: "session",
          session_id: target.sessionId,
          around_seq: target.aroundSeq,
          window_turns: DEFAULT_WINDOW_TURNS,
          fold_tools: foldTools,
          max_chars: DEFAULT_WINDOW_MAX_CHARS,
          node: target.node,
        });
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => ({
          ...prev,
          [target.rowKey]: {
            open: true,
            loading: false,
            loadingMore: false,
            error: null,
            foldTools,
            data: res,
            expandedEvents: {},
          },
        }));
      } catch (err) {
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => ({
          ...prev,
          [target.rowKey]: {
            open: true,
            loading: false,
            loadingMore: false,
            error: err instanceof Error ? err.message : String(err),
            foldTools,
            data: prev[target.rowKey]?.data ?? null,
            expandedEvents: prev[target.rowKey]?.expandedEvents ?? {},
          },
        }));
      }
    },
    []
  );

  const handleToggleWindow = useCallback(
    (target: WindowTarget) => {
      const existing = windowStates[target.rowKey];
      if (existing?.open) {
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return { ...prev, [target.rowKey]: { ...cur, open: false } };
        });
        return;
      }
      if (existing?.loading) return;
      void fetchSessionWindow(target, existing?.foldTools ?? true);
    },
    [fetchSessionWindow, windowStates]
  );

  const handleToggleFoldTools = useCallback(
    (target: WindowTarget) => {
      const existing = windowStates[target.rowKey];
      if (!existing || existing.loading || existing.loadingMore) return;
      void fetchSessionWindow(target, !existing.foldTools);
    },
    [fetchSessionWindow, windowStates]
  );

  const handleLoadMoreWindow = useCallback(
    async (target: WindowTarget) => {
      const existing = windowStates[target.rowKey];
      if (
        !existing?.data ||
        !existing.data.truncated ||
        existing.data.nextSeq == null ||
        existing.loading ||
        existing.loadingMore
      ) {
        return;
      }
      const gen = searchGenRef.current;
      const nextSeq = existing.data.nextSeq;
      const endSeq = existing.data.window?.endSeq ?? undefined;
      const foldTools = existing.foldTools;

      setWindowStates((prev) => {
        const cur = prev[target.rowKey];
        if (!cur) return prev;
        return {
          ...prev,
          [target.rowKey]: { ...cur, loadingMore: true, error: null },
        };
      });

      try {
        const more = await api.querySessionGraph<SessionGraphSessionResponse>({
          operation: "session",
          session_id: target.sessionId,
          start_seq: nextSeq,
          end_seq: endSeq,
          fold_tools: foldTools,
          max_chars: DEFAULT_WINDOW_MAX_CHARS,
          node: target.node,
        });
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur || !cur.data) return prev;
          const prevData = cur.data;
          const moreEntries = Array.isArray(more.entries) ? more.entries : [];
          const stuckSameNextSeq =
            moreEntries.length === 0 && more.nextSeq === nextSeq;
          const mergedEntries = [...prevData.entries, ...moreEntries];
          const lastSeq =
            mergedEntries.length > 0
              ? mergedEntries[mergedEntries.length - 1].seq
              : prevData.window.endSeq;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              loadingMore: false,
              error: null,
              data: {
                ...more,
                entries: mergedEntries,
                truncated: stuckSameNextSeq ? false : Boolean(more.truncated),
                nextSeq: stuckSameNextSeq ? null : more.nextSeq,
                usedChars: prevData.usedChars + (more.usedChars ?? 0),
                budgetChars: prevData.budgetChars + (more.budgetChars ?? 0),
                window: {
                  ...prevData.window,
                  endSeq: more.window?.endSeq ?? lastSeq ?? prevData.window.endSeq,
                },
              },
            },
          };
        });
      } catch (err) {
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              loadingMore: false,
              error: err instanceof Error ? err.message : String(err),
            },
          };
        });
      }
    },
    [windowStates]
  );

  const handleToggleRawEvent = useCallback(
    async (
      target: WindowTarget,
      entryKey: string,
      eventSeq: number,
      forceRetry = false
    ) => {
      const existingWin = windowStates[target.rowKey];
      const existingEv = existingWin?.expandedEvents[entryKey];
      if (!forceRetry && existingEv?.open) {
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              expandedEvents: {
                ...cur.expandedEvents,
                [entryKey]: { ...cur.expandedEvents[entryKey], open: false },
              },
            },
          };
        });
        return;
      }
      if (existingEv?.loading) return;
      if (!forceRetry && existingEv?.event) {
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              expandedEvents: {
                ...cur.expandedEvents,
                [entryKey]: { ...cur.expandedEvents[entryKey], open: true },
              },
            },
          };
        });
        return;
      }

      const gen = searchGenRef.current;
      setWindowStates((prev) => {
        const cur = prev[target.rowKey];
        if (!cur) return prev;
        return {
          ...prev,
          [target.rowKey]: {
            ...cur,
            expandedEvents: {
              ...cur.expandedEvents,
              [entryKey]: {
                open: true,
                loading: true,
                error: null,
                event: null,
              },
            },
          },
        };
      });

      try {
        const res = await api.querySessionGraph<SessionGraphEventResponse>({
          operation: "event",
          session_id: target.sessionId,
          seq: eventSeq,
          node: target.node,
        });
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              expandedEvents: {
                ...cur.expandedEvents,
                [entryKey]: {
                  open: true,
                  loading: false,
                  error: null,
                  event: res.event,
                },
              },
            },
          };
        });
      } catch (err) {
        if (searchGenRef.current !== gen) return;
        setWindowStates((prev) => {
          const cur = prev[target.rowKey];
          if (!cur) return prev;
          return {
            ...prev,
            [target.rowKey]: {
              ...cur,
              expandedEvents: {
                ...cur.expandedEvents,
                [entryKey]: {
                  open: true,
                  loading: false,
                  error: err instanceof Error ? err.message : String(err),
                  event: null,
                },
              },
            },
          };
        });
      }
    },
    [windowStates]
  );

  const renderWindowSection = (target: WindowTarget) => {
    const winState = windowStates[target.rowKey];
    const isOpen = Boolean(winState?.open);
    const data = winState?.data ?? null;
    const windowStart =
      data?.window?.startSeq ??
      (data && data.entries.length > 0 ? data.entries[0].seq : target.anchorStartSeq);
    const windowEnd =
      data?.window?.endSeq ??
      (data && data.entries.length > 0
        ? data.entries[data.entries.length - 1].seq
        : target.anchorEndSeq);

    return (
      <>
        <div className="sg-card-actions">
          <button
            type="button"
            className={`btn btn-sm sg-window-toggle-btn ${isOpen ? "active" : ""}`}
            disabled={!online}
            onClick={() => handleToggleWindow(target)}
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
                  disabled={winState.loading || winState.loadingMore}
                  onChange={() => handleToggleFoldTools(target)}
                />
                <span>{t.sessiongraph.foldToolsLabel}</span>
              </label>
            </div>

            {winState.loading && !data ? (
              <div className="sg-window-loading">
                <RefreshCw size={13} className="spin" />
                <span>{t.sessiongraph.loadingWindow}</span>
              </div>
            ) : winState.error && !data ? (
              <div className="sg-window-error">
                <span>{winState.error}</span>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={!online}
                  onClick={() => void fetchSessionWindow(target, winState.foldTools)}
                >
                  <RefreshCw size={12} />
                  <span>{t.app.retry}</span>
                </button>
              </div>
            ) : data ? (
              <>
                {winState.error && (
                  <div className="sg-window-error">
                    <span>{winState.error}</span>
                  </div>
                )}

                {data.entries.length === 0 ? (
                  <div className="sg-window-empty">{t.sessiongraph.windowEmpty}</div>
                ) : (
                  <div className="sg-window-entries">
                    {data.entries.map((entry, idx) => {
                      const entryKey = `${entry.seq}:${idx}`;
                      const isAnchored =
                        entry.seq >= target.anchorStartSeq &&
                        entry.seq <= target.anchorEndSeq;
                      const kindTone = ENTRY_KIND_TONE[entry.kind] ?? "slate";
                      const evState = winState.expandedEvents[entryKey];
                      const eventSeq = entry.eventSeq ?? entry.seq;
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
                                  disabled={!online || Boolean(evState?.loading)}
                                  onClick={() =>
                                    void handleToggleRawEvent(
                                      target,
                                      entryKey,
                                      eventSeq
                                    )
                                  }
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
                                <div className="sg-folded-error-hint mono">
                                  {summary.errorHint}
                                </div>
                              ) : !hasSummaryDetails ? (
                                <div className="sg-window-entry-text sg-folded-fallback mono">
                                  {entry.text}
                                </div>
                              ) : null}

                              {evState?.open && (
                                <div className="sg-event-detail">
                                  {evState.loading ? (
                                    <div className="sg-window-loading">
                                      <RefreshCw size={12} className="spin" />
                                      <span>{t.sessiongraph.loadingEvent}</span>
                                    </div>
                                  ) : evState.error ? (
                                    <div className="sg-window-error">
                                      <span>{evState.error}</span>
                                      <button
                                        type="button"
                                        className="btn btn-sm"
                                        disabled={!online}
                                        onClick={() =>
                                          void handleToggleRawEvent(
                                            target,
                                            entryKey,
                                            eventSeq,
                                            true
                                          )
                                        }
                                      >
                                        <RefreshCw size={12} />
                                        <span>{t.app.retry}</span>
                                      </button>
                                    </div>
                                  ) : evState.event ? (
                                    <>
                                      <div className="sg-event-detail-head mono">
                                        <span>{evState.event.type}</span>
                                        <span>{`seq #${evState.event.seq}`}</span>
                                      </div>
                                      <pre className="sg-event-pre mono">
                                        {formatRawEventPayload(evState.event)}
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
                      disabled={!online || winState.loading || winState.loadingMore}
                      onClick={() => void handleLoadMoreWindow(target)}
                    >
                      {winState.loadingMore && (
                        <RefreshCw size={12} className="spin" />
                      )}
                      <span>
                        {winState.loadingMore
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
      ...(remoteHubs.length > 0
        ? [{ value: "all", label: t.sessiongraph.nodeAll }]
        : []),
      ...remoteHubs
        .filter((h) => h.enabled)
        .map((h) => ({
          value: h.peer_prefix || h.id,
          label: `${h.display_name} (${h.peer_prefix})`,
        })),
    ],
    [remoteHubs, t.sessiongraph.nodeAll, t.sessiongraph.nodeLocal]
  );

  const hasResults = hits !== null || recallCards !== null;

  return (
    <div className="page-scroll">
      {/* Search & Index Controls Card */}
      <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 12,
            flexWrap: "wrap",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 8, fontSize: "var(--text-sm)", color: "var(--text-secondary)" }}>
            <Database size={14} style={{ flexShrink: 0 }} />
            {status?.indexed ? (
              <span className="sg-status-stats">
                <span>
                  {fmt(t.sessiongraph.statsIndexed, {
                    sessions: status.sessions,
                    entries: status.entries,
                    workspaces: status.workspaces,
                    size: formatBytes(status.bytes),
                  })}
                </span>
                {typeof status.digests === "number" && (
                  <span className="pill slate sg-status-digest-pill">
                    {resolvedLocale === "zh-CN"
                      ? `${status.digests} 精简卡`
                      : `${status.digests} digests`}
                  </span>
                )}
              </span>
            ) : (
              <span>{t.sessiongraph.statsNotIndexed}</span>
            )}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            {onOpenWizard && (
              <button
                type="button"
                className="btn btn-sm"
                disabled={!online}
                onClick={onOpenWizard}
              >
                <SlidersHorizontal size={13} />
                {t.sessiongraph.setupSourcesBtn}
              </button>
            )}
            <button
              type="button"
              className="btn btn-sm"
              disabled={!online || reindexing}
              onClick={() => void handleReindex()}
            >
              <RefreshCw size={13} className={reindexing ? "spin" : ""} />
              {reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            </button>
          </div>
        </div>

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
              onChange={(e) => setQuery(e.target.value)}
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
              onClick={() => handleModeChange("recall")}
            >
              <Layers size={13} />
              <span>{t.sessiongraph.modeRecall}</span>
            </button>
            <button
              type="button"
              className={`sg-mode-btn ${searchMode === "search" ? "active" : ""}`}
              aria-pressed={searchMode === "search"}
              title={t.sessiongraph.modeSearchHint}
              onClick={() => handleModeChange("search")}
            >
              <FileText size={13} />
              <span>{t.sessiongraph.modeSearch}</span>
            </button>
          </div>

          <SelectDropdown
            value={sourceFilter}
            options={sourceOptions}
            onChange={setSourceFilter}
            ariaLabel={t.sessiongraph.sourceLabel}
            minWidth={146}
          />

          {remoteHubs.length > 0 && (
            <SelectDropdown
              value={nodeFilter}
              options={nodeOptions}
              onChange={setNodeFilter}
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
            onChange={(e) => setWorkspaceFilter(e.target.value)}
          />
          <datalist id="sg-workspaces-list">
            {workspaces.map((ws) => (
              <option key={ws.workspace} value={ws.workspace} />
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
              onClick={() => {
                searchGenRef.current += 1;
                setQuery("");
                setSourceFilter("");
                setWorkspaceFilter("");
                setHits(null);
                setRecallCards(null);
                setRecallTotalChars(0);
                setRecallEstimatedTokens(0);
                setRecallDegraded(false);
                setRecallRemoteErrors([]);
                setWindowStates({});
                setErrorMsg(null);
              }}
            >
              <X size={14} />
            </button>
          )}
        </form>

        {reindexNotice && (
          <div style={{ fontSize: "var(--text-sm)", color: "var(--green)" }}>
            {reindexNotice}
          </div>
        )}

        {errorMsg && (
          <div style={{ fontSize: "var(--text-sm)", color: "var(--red)" }}>
            {errorMsg}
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

          {recallRemoteErrors.length > 0 && (
            <div className="sg-remote-warning">
              {recallRemoteErrors
                .map((err) => `${err.displayName || err.hubId}: ${err.error}`)
                .join(" · ")}
            </div>
          )}

          {recallCards.length === 0 ? (
            <div className="empty-state" style={{ padding: "28px 12px" }}>
              {fmt(t.sessiongraph.noResults, { query: lastQueryLabel })}
            </div>
          ) : (
            <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              {recallCards.map((card, index) => {
                const tone = SOURCE_TONE[card.source] ?? "slate";
                const rowKey = `recall:${card.source}:${card.sessionId}:${card.chunkIdx}:${card.startSeq}:${index}`;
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

                    {renderWindowSection({
                      rowKey,
                      sessionId: card.sessionId,
                      aroundSeq: Math.floor((card.startSeq + card.endSeq) / 2),
                      anchorStartSeq: card.startSeq,
                      anchorEndSeq: card.endSeq,
                      node: resolveTargetNode(card, nodeFilter),
                    })}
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
                const rowKey = `${hit.source}:${hit.sessionId}:${hit.seq}:${index}`;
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

                    {renderWindowSection({
                      rowKey,
                      sessionId: hit.sessionId,
                      aroundSeq: hit.seq,
                      anchorStartSeq: hit.seq,
                      anchorEndSeq: hit.seq,
                      node: resolveTargetNode(hit, nodeFilter),
                    })}
                  </article>
                );
              })}
            </div>
          )}
        </section>
      )}
    </div>
  );
};
