import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, CheckCircle2, X } from "lucide-react";
import { api } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type { DropdownOption } from "./Dropdown";
import type {
  PeerStatusSummary,
  RemoteHubSummary,
  Room,
  SessionGraphEventResponse,
  SessionGraphHit,
  SessionGraphIndexResponse,
  SessionGraphRecallCard,
  SessionGraphRecallResponse,
  SessionGraphRemoteError,
  SessionGraphProgressPayload,
  SessionGraphQueryRequest,
  SessionGraphSearchResponse,
  SessionGraphSessionResponse,
  SessionGraphStatusResponse,
  SessionGraphTimelineResponse,
  SessionGraphTimelineSession,
  SessionGraphTouchedFile,
  SessionGraphTouchedResponse,
  SessionGraphTraceResponse,
  SessionGraphWorkspaceStat,
  SessionGraphWorkspacesResponse,
} from "../types";
import { IndexProgress } from "../features/sessiongraph/query/view/IndexProgress";
import { selectProgress } from "../features/sessiongraph/sync/model";
import {
  isInspectorContinuationStalled,
  mergeInspectorWindow,
} from "../features/sessiongraph/query/model/preview";
import {
  feedRowKey,
  readFeedPage,
  type FeedCursor,
  type FeedPauseReason,
} from "../features/sessiongraph/query/model/feed";
import { MemoryCommandDeck } from "./memory/MemoryCommandDeck";
import { MemoryDashboard } from "./memory/MemoryDashboard";
import { MemoryFeed } from "./memory/MemoryFeed";
import { MemoryInspector } from "./memory/MemoryInspector";
import { SendMemoryDialog } from "./memory/SendMemoryDialog";
import {
  buildSessionCacheKey,
  computeLoadMoreEndSeq,
  computeSince,
  loadRecentSearches,
  MAX_RECENT_SEARCHES,
  RECALL_PAGE_SIZE,
  resolveTargetNode,
  saveRecentSearches,
  SEARCH_PAGE_SIZE,
  shortBaseName,
  SOURCES,
  TIMELINE_PAGE_SIZE,
  TOUCHED_PAGE_SIZE,
  type ExpandedEventState,
  type InspectorTab,
  type SearchMode,
  type SelectedTarget,
  type ShareMemoryPayload,
  type TimeRangeKey,
} from "./memory/memoryUtils";

interface SendToastState {
  roomId: string;
  targetLabel: string;
}

export interface SessionGraphViewProps {
  online: boolean;
  syncing?: boolean;
  progress?: SessionGraphProgressPayload | null;
  onOpenWizard?: () => void;
  remoteHubs?: RemoteHubSummary[];
  rooms?: Room[];
  peers?: PeerStatusSummary[];
  onNavigateToRoom?: (roomId: string) => void;
}

export const SessionGraphView: React.FC<SessionGraphViewProps> = ({
  online,
  syncing,
  progress,
  onOpenWizard,
  remoteHubs = [],
  rooms = [],
  peers = [],
  onNavigateToRoom,
}) => {
  const { t, reducedMotion } = usePreferences();
  const sync = selectProgress(
    { syncing: !!syncing, progress },
    { foreground: true, visible: true, reducedMotion },
  );

  const [query, setQuery] = useState("");
  const [activeQuery, setActiveQuery] = useState("");
  const [searchMode, setSearchMode] = useState<SearchMode>("recall");
  const [sourceFilter, setSourceFilter] = useState<string>("");
  const [workspaceFilter, setWorkspaceFilter] = useState<string>("");
  const [timeRange, setTimeRange] = useState<TimeRangeKey>("all");
  const [nodeScope, setNodeScope] = useState({ filter: "local", generation: 0 });
  const nodeScopeRef = useRef(nodeScope);
  const nodeFilter = nodeScope.filter;
  const [roleFilter, setRoleFilter] = useState<string>("");
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [recentSearches, setRecentSearches] = useState<string[]>(() => loadRecentSearches());

  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [workspaces, setWorkspaces] = useState<SessionGraphWorkspaceStat[]>([]);
  const [recentSessions, setRecentSessions] = useState<SessionGraphTimelineSession[]>([]);
  const [recentTruncated, setRecentTruncated] = useState(false);
  const [recentPauseReason, setRecentPauseReason] = useState<FeedPauseReason | null>(null);
  const [loadingRecent, setLoadingRecent] = useState(false);
  const [loadingMoreRecent, setLoadingMoreRecent] = useState(false);

  const [recentErrors, setRecentErrors] = useState<SessionGraphRecallCard[]>([]);
  const [recentErrorsLoading, setRecentErrorsLoading] = useState(false);

  const [recallCards, setRecallCards] = useState<SessionGraphRecallCard[] | null>(null);
  const [recallTotalChars, setRecallTotalChars] = useState(0);
  const [recallEstimatedTokens, setRecallEstimatedTokens] = useState(0);
  const [recallDegraded, setRecallDegraded] = useState(false);
  const [recallRemoteErrors, setRecallRemoteErrors] = useState<SessionGraphRemoteError[]>([]);
  const [hits, setHits] = useState<SessionGraphHit[] | null>(null);
  const [touchedFiles, setTouchedFiles] = useState<SessionGraphTouchedFile[] | null>(null);
  const [totalHits, setTotalHits] = useState(0);
  const [truncated, setTruncated] = useState(false);
  const [resultsPauseReason, setResultsPauseReason] = useState<FeedPauseReason | null>(null);

  const [searching, setSearching] = useState(false);
  const [loadingMoreResults, setLoadingMoreResults] = useState(false);
  const [reindexing, setReindexing] = useState(false);
  const [reindexNotice, setReindexNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // L3 Inspector state
  const [selected, setSelected] = useState<SelectedTarget | null>(null);
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>("context");
  const [windowTurns, setWindowTurns] = useState<number>(4);
  const [budgetChars, setBudgetChars] = useState<number>(12000);
  const [inspectorFoldTools, setInspectorFoldTools] = useState(true);
  const [inspectorLoading, setInspectorLoading] = useState(false);
  const [inspectorLoadingMore, setInspectorLoadingMore] = useState(false);
  const [inspectorLoadingEarlier, setInspectorLoadingEarlier] = useState(false);
  const [inspectorError, setInspectorError] = useState<string | null>(null);
  const [inspectorContinuationError, setInspectorContinuationError] = useState<string | null>(null);
  const [inspectorData, setInspectorData] = useState<SessionGraphSessionResponse | null>(null);
  const [expandedEvents, setExpandedEvents] = useState<Record<string, ExpandedEventState>>({});

  // Lazy-loaded Inspector sub-tab state + caches
  const [sessionFiles, setSessionFiles] = useState<SessionGraphTouchedFile[] | null>(null);
  const [sessionFilesLoading, setSessionFilesLoading] = useState(false);
  const [sessionTrace, setSessionTrace] = useState<SessionGraphTraceResponse | null>(null);
  const [sessionTraceLoading, setSessionTraceLoading] = useState(false);
  const filesCacheRef = useRef<Map<string, SessionGraphTouchedFile[]>>(new Map());
  const traceCacheRef = useRef<Map<string, SessionGraphTraceResponse | null>>(new Map());

  // Collaboration share dialog + toast
  const [sharePayload, setSharePayload] = useState<ShareMemoryPayload | null>(null);
  const [sendToast, setSendToast] = useState<SendToastState | null>(null);

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const inspectorScrollRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const metaGenRef = useRef(0);
  const feedGenRef = useRef(0);
  const timelineGenRef = useRef(0);
  const feedCursor = useRef<FeedCursor | null>(null);
  const recentCursor = useRef<FeedCursor | null>(null);
  const pendingFeed = useRef<FeedCursor | null>(null);
  const pendingRecent = useRef<FeedCursor | null>(null);
  const recentRetryPage = useRef<FeedCursor | null>(null);
  const feedRetryPage = useRef<FeedCursor | null>(null);
  const inspectorGenRef = useRef(0);
  const filesGenRef = useRef(0);
  const traceGenRef = useRef(0);
  const errorsGenRef = useRef(0);
  const selectedRef = useRef<SelectedTarget | null>(null);
  selectedRef.current = selected;

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
    };
  }, []);

  const pushRecentSearch = useCallback((term: string) => {
    const clean = term.trim();
    if (!clean) return;
    setRecentSearches((prev) => {
      const next = [clean, ...prev.filter((x) => x !== clean)].slice(0, MAX_RECENT_SEARCHES);
      saveRecentSearches(next);
      return next;
    });
  }, []);

  const handleClearHistory = useCallback(() => {
    setRecentSearches([]);
    saveRecentSearches([]);
  }, []);

  const copyText = useCallback(async (key: string, value: string) => {
    const scope = nodeScopeRef.current;
    let copied = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(value);
        copied = true;
      }
    } catch {
      // Fallback below
    }
    if (scope !== nodeScopeRef.current) return;
    if (!copied) {
      try {
        const ta = document.createElement("textarea");
        ta.value = value;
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
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedKey(null);
        copyTimerRef.current = null;
      }, 1800);
    }
  }, []);

  const showSendToast = useCallback((roomId: string, targetLabel: string) => {
    setSendToast({ roomId, targetLabel });
    if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => {
      setSendToast(null);
      toastTimerRef.current = null;
    }, 6500);
  }, []);

  const sourceLabel = useCallback(
    (src: string): string => {
      const map = t.sessiongraph.sources as Record<string, string>;
      return src in map ? map[src] : src;
    },
    [t.sessiongraph.sources]
  );

  const entryKindLabel = useCallback(
    (kind: string): string => {
      const map = t.sessiongraph.entryKinds as Record<string, string>;
      return kind in map ? map[kind] : kind;
    },
    [t.sessiongraph.entryKinds]
  );

  const loadRecentErrors = useCallback(
    async (node: string, schemaVersion?: number) => {
      if (!online || (schemaVersion != null && schemaVersion < 6)) {
        setRecentErrors([]);
        setRecentErrorsLoading(false);
        return;
      }
      if (schemaVersion == null) {
        // Older v4/v5 daemons lack strict has_errors filtering; keep dashboard honest.
        setRecentErrors([]);
        setRecentErrorsLoading(false);
        return;
      }
      const gen = ++errorsGenRef.current;
      setRecentErrorsLoading(true);
      try {
        const res = await api.querySessionGraph<SessionGraphRecallResponse>({
          operation: "recall",
          query: "error failed 报错",
          has_errors: true,
          node: node.trim() || undefined,
          limit: 5,
        });
        if (errorsGenRef.current !== gen) return;
        setRecentErrors(Array.isArray(res?.cards) ? res.cards : []);
      } catch {
        if (errorsGenRef.current !== gen) return;
        setRecentErrors([]);
      } finally {
        if (errorsGenRef.current === gen) setRecentErrorsLoading(false);
      }
    },
    [online]
  );

  // Node-aware metadata loader (fixes multi-machine nodeFilter split-brain)
  const loadMeta = useCallback(
    async (node: string) => {
      if (!online) return;
      const gen = ++metaGenRef.current;
      const trimmedNode = node.trim() || undefined;
      try {
        const st = await api.sessionGraphStatus(trimmedNode);
        if (metaGenRef.current !== gen) return;
        setStatus(st);
        if (st.indexed) {
          const ws = await api.querySessionGraph<SessionGraphWorkspacesResponse>({
            operation: "workspaces",
            limit: 50,
            node: trimmedNode,
          });
          if (metaGenRef.current !== gen) return;
          setWorkspaces(Array.isArray(ws?.workspaces) ? ws.workspaces : []);
          void loadRecentErrors(node, st.schemaVersion);
        } else {
          setWorkspaces([]);
          setRecentErrors([]);
        }
      } catch {
        // Graceful fallback
      }
    },
    [loadRecentErrors, online]
  );

  useEffect(() => {
    void loadMeta(nodeScope.filter);
  }, [loadMeta, nodeScope, syncing]);

  const loadRecentTimeline = useCallback(
    async (
      src: string,
      ws: string,
      range: TimeRangeKey,
      node: string,
      append = false,
      retry = false
    ) => {
      if (!online || !status?.indexed) return;
      const prior = retry
        ? recentRetryPage.current
        : append
          ? recentCursor.current
          : null;
      if (append && (!prior || pendingRecent.current === prior)) return;
      if (!append) {
        recentCursor.current = null;
        recentRetryPage.current = null;
        setRecentPauseReason(null);
        setRecentTruncated(false);
      }
      pendingRecent.current = prior;
      const gen = ++timelineGenRef.current;
      if (append) setLoadingMoreRecent(true);
      else setLoadingRecent(true);
      try {
        const request: SessionGraphQueryRequest = prior?.request ?? {
          operation: "timeline",
          source: src.trim() || undefined,
          workspace: ws.trim() || undefined,
          since: computeSince(range),
          node: node.trim() || undefined,
          limit: TIMELINE_PAGE_SIZE,
          offset: 0,
        };
        const res = await api.querySessionGraph<SessionGraphTimelineResponse>(request);
        if (timelineGenRef.current !== gen) return;
        const list = Array.isArray(res?.sessions) ? res.sessions : [];
        const { added, next, retry: retryPage, pauseReason } = readFeedPage(
          request,
          res,
          list,
          prior ?? undefined
        );
        recentCursor.current = next;
        recentRetryPage.current = pauseReason ? retryPage : null;
        setRecentPauseReason(pauseReason);
        setRecentSessions(prev => append ? [...prev, ...added] : added);
        setRecentTruncated(next !== null);
      } catch {
        if (timelineGenRef.current !== gen) return;
        if (!append) {
          setRecentSessions([]);
          setRecentTruncated(false);
        }
      } finally {
        if (timelineGenRef.current === gen) {
          pendingRecent.current = null;
          setLoadingRecent(false);
          setLoadingMoreRecent(false);
        }
      }
    },
    [online, status?.indexed]
  );

  useEffect(() => {
    if (!activeQuery && !errorsOnly && searchMode !== "touched" && status?.indexed && online) {
      void loadRecentTimeline(sourceFilter, workspaceFilter, timeRange, nodeFilter);
    }
  }, [
    activeQuery,
    errorsOnly,
    loadRecentTimeline,
    nodeFilter,
    online,
    searchMode,
    sourceFilter,
    status?.indexed,
    syncing,
    timeRange,
    workspaceFilter,
  ]);

  const scrollToAnchor = useCallback((smooth = true) => {
    const container = inspectorScrollRef.current;
    if (!container) return;
    const anchorEl = container.querySelector<HTMLElement>(".gm-msg.anchored");
    if (!anchorEl) return;
    anchorEl.scrollIntoView({ behavior: smooth ? "smooth" : "auto", block: "center" });
  }, []);

  // Lazy-load Files sub-tab only when clicked (cached per node+sessionId)
  const ensureSessionFiles = useCallback(async (target: SelectedTarget) => {
    const key = buildSessionCacheKey(target.sessionId, target.node);
    if (filesCacheRef.current.has(key)) {
      setSessionFiles(filesCacheRef.current.get(key) ?? []);
      setSessionFilesLoading(false);
      return;
    }
    const gen = ++filesGenRef.current;
    setSessionFiles(null);
    setSessionFilesLoading(true);
    try {
      const res = await api.querySessionGraph<SessionGraphTouchedResponse>({
        operation: "touched",
        session_id: target.sessionId,
        limit: 60,
        node: target.node,
      });
      if (filesGenRef.current !== gen) return;
      const files = Array.isArray(res?.files) ? res.files : [];
      filesCacheRef.current.set(key, files);
      if (filesGenRef.current === gen && selectedRef.current?.sessionId === target.sessionId) {
        setSessionFiles(files);
      }
    } catch {
      if (filesGenRef.current === gen && selectedRef.current?.sessionId === target.sessionId) {
        setSessionFiles([]);
      }
    } finally {
      if (filesGenRef.current === gen) setSessionFilesLoading(false);
    }
  }, []);

  // Lazy-load Lineage sub-tab only when clicked (cached per node+sessionId)
  const ensureSessionTrace = useCallback(async (target: SelectedTarget) => {
    const key = buildSessionCacheKey(target.sessionId, target.node);
    if (traceCacheRef.current.has(key)) {
      setSessionTrace(traceCacheRef.current.get(key) ?? null);
      setSessionTraceLoading(false);
      return;
    }
    const gen = ++traceGenRef.current;
    setSessionTrace(null);
    setSessionTraceLoading(true);
    try {
      const res = await api.querySessionGraph<SessionGraphTraceResponse>({
        operation: "trace",
        session_id: target.sessionId,
        depth: 3,
        node: target.node,
      });
      if (traceGenRef.current !== gen) return;
      traceCacheRef.current.set(key, res);
      if (traceGenRef.current === gen && selectedRef.current?.sessionId === target.sessionId) {
        setSessionTrace(res);
      }
    } catch {
      if (traceGenRef.current === gen && selectedRef.current?.sessionId === target.sessionId) {
        setSessionTrace(null);
      }
    } finally {
      if (traceGenRef.current === gen) setSessionTraceLoading(false);
    }
  }, []);

  const handleInspectorTabChange = useCallback(
    (tab: InspectorTab) => {
      setInspectorTab(tab);
      const target = selectedRef.current;
      if (!target) return;
      if (tab === "files") void ensureSessionFiles(target);
      else if (tab === "lineage") void ensureSessionTrace(target);
    },
    [ensureSessionFiles, ensureSessionTrace]
  );

  const fetchInspector = useCallback(
    async (
      target: SelectedTarget,
      opts?: { foldTools?: boolean; turns?: number; maxChars?: number; resetTab?: boolean }
    ) => {
      const nextFold = opts?.foldTools ?? inspectorFoldTools;
      const nextTurns = opts?.turns ?? windowTurns;
      const nextBudget = opts?.maxChars ?? budgetChars;
      const prevTarget = selectedRef.current;
      const isNewSession =
        prevTarget?.sessionId !== target.sessionId || prevTarget?.node !== target.node;

      const gen = ++inspectorGenRef.current;
      setSelected(target);
      setInspectorFoldTools(nextFold);
      setWindowTurns(nextTurns);
      setBudgetChars(nextBudget);
      setInspectorLoading(true);
      setInspectorLoadingMore(false);
      setInspectorLoadingEarlier(false);
      setInspectorError(null);
      setInspectorContinuationError(null);
      setExpandedEvents({});

      if (opts?.resetTab || isNewSession) {
        setInspectorTab("context");
        // Cancel any in-flight sub-tab requests from the previous session
        filesGenRef.current += 1;
        traceGenRef.current += 1;
        setSessionFilesLoading(false);
        setSessionTraceLoading(false);
        const key = buildSessionCacheKey(target.sessionId, target.node);
        setSessionFiles(filesCacheRef.current.has(key) ? filesCacheRef.current.get(key) ?? [] : null);
        setSessionTrace(traceCacheRef.current.has(key) ? traceCacheRef.current.get(key) ?? null : null);
        setInspectorData(null);
      }

      try {
        const payload =
          target.aroundSeq !== null
            ? {
                operation: "session" as const,
                session_id: target.sessionId,
                around_seq: target.aroundSeq,
                window_turns: nextTurns,
                fold_tools: nextFold,
                max_chars: nextBudget,
                node: target.node,
              }
            : {
                operation: "session" as const,
                session_id: target.sessionId,
                start_seq: 0,
                fold_tools: nextFold,
                max_chars: nextBudget,
                node: target.node,
              };
        const res = await api.querySessionGraph<SessionGraphSessionResponse>(payload);
        if (inspectorGenRef.current !== gen) return;
        setInspectorData(res);
        if (target.anchorStartSeq >= 0) {
          window.requestAnimationFrame(() => {
          window.requestAnimationFrame(() => {
            if (inspectorGenRef.current === gen) scrollToAnchor(false);
          });
          });
        }
      } catch (err) {
        if (inspectorGenRef.current !== gen) return;
        setInspectorError(err instanceof Error ? err.message : String(err));
      } finally {
        if (inspectorGenRef.current === gen) {
          setInspectorLoading(false);
        }
      }
    },
    [budgetChars, inspectorFoldTools, scrollToAnchor, windowTurns]
  );

  const handleCloseInspector = useCallback(() => {
    inspectorGenRef.current += 1;
    filesGenRef.current += 1;
    traceGenRef.current += 1;
    selectedRef.current = null;
    setSelected(null);
    setInspectorData(null);
    setInspectorError(null);
    setInspectorContinuationError(null);
    setInspectorLoading(false);
    setInspectorLoadingMore(false);
    setInspectorLoadingEarlier(false);
    setExpandedEvents({});
    setSessionFiles(null);
    setSessionTrace(null);
    setSessionFilesLoading(false);
    setSessionTraceLoading(false);
  }, []);

  const handleReloadWindow = useCallback(() => {
    const target = selectedRef.current;
    if (!target) return;
    setInspectorContinuationError(null);
    void fetchInspector(target);
  }, [fetchInspector]);

  const handleSelectRecallCard = useCallback(
    (card: SessionGraphRecallCard, rowKey: string) => {
      void fetchInspector({
        rowKey,
        sessionId: card.sessionId,
        source: card.source,
        title: card.title || t.sessiongraph.untitledSession,
        workspace: card.workspace,
        aroundSeq: Math.floor((card.startSeq + card.endSeq) / 2),
        anchorStartSeq: card.startSeq,
        anchorEndSeq: card.endSeq,
        node: resolveTargetNode(card, nodeFilter),
      });
    },
    [fetchInspector, nodeFilter, t.sessiongraph.untitledSession]
  );

  const handleSelectHit = useCallback(
    (hit: SessionGraphHit, rowKey: string) => {
      void fetchInspector({
        rowKey,
        sessionId: hit.sessionId,
        source: hit.source,
        title: hit.title || t.sessiongraph.untitledSession,
        workspace: hit.workspace,
        aroundSeq: hit.seq,
        anchorStartSeq: hit.seq,
        anchorEndSeq: hit.seq,
        node: resolveTargetNode(hit, nodeFilter),
      });
    },
    [fetchInspector, nodeFilter, t.sessiongraph.untitledSession]
  );

  const handleSelectRecent = useCallback(
    (sess: SessionGraphTimelineSession) => {
      const nodeMeta = sess as unknown as { nodeId?: string; peerPrefix?: string };
      void fetchInspector({
        rowKey: feedRowKey(sess, nodeFilter),
        sessionId: sess.sessionId,
        source: sess.source,
        title: sess.title || t.sessiongraph.untitledSession,
        workspace: sess.workspace,
        aroundSeq: null,
        anchorStartSeq: -1,
        anchorEndSeq: -1,
        node: resolveTargetNode(nodeMeta, nodeFilter),
      });
    },
    [fetchInspector, nodeFilter, t.sessiongraph.untitledSession]
  );

  const handleSelectSessionById = useCallback(
    (sessionId: string, source = "", title = "", workspace = "", node?: string) => {
      void fetchInspector({
        rowKey: `sid:${sessionId}`,
        sessionId,
        source: source || "dsh",
        title: title || sessionId.slice(0, 18),
        workspace,
        aroundSeq: null,
        anchorStartSeq: -1,
        anchorEndSeq: -1,
        node: node || (nodeFilter !== "local" && nodeFilter !== "all" ? nodeFilter : undefined),
      });
    },
    [fetchInspector, nodeFilter]
  );

  const runSearch = useCallback(
    async (opts?: {
      query?: string;
      mode?: SearchMode;
      source?: string;
      workspace?: string;
      range?: TimeRangeKey;
      node?: string;
      role?: string;
      hasErrors?: boolean;
      recordHistory?: boolean;
    }) => {
      const nextQ = (opts?.query ?? query).trim();
      const nextMode = opts?.mode ?? searchMode;
      const nextSource = (opts?.source ?? sourceFilter).trim();
      const nextWorkspace = (opts?.workspace ?? workspaceFilter).trim();
      const nextRange = opts?.range ?? timeRange;
      const nextNode = (opts?.node ?? nodeFilter).trim();
      const nextRole = (opts?.role ?? roleFilter).trim();
      const nextErrorsOnly = opts?.hasErrors ?? errorsOnly;

      feedCursor.current = null;
      feedRetryPage.current = null;
      setResultsPauseReason(null);
      setTruncated(false);
      timelineGenRef.current++;
      recentCursor.current = null;
      recentRetryPage.current = null;
      setRecentPauseReason(null);
      setRecentTruncated(false);
      setLoadingRecent(false);
      setLoadingMoreRecent(false);

      if (nextMode === "touched") {
        const gen = ++feedGenRef.current;
        setSearching(true);
        setLoadingMoreResults(false);
        setErrorMsg(null);
        setActiveQuery(nextQ);
        if (opts?.recordHistory && nextQ) pushRecentSearch(nextQ);
        try {
          const request: SessionGraphQueryRequest = {
            operation: "touched",
            query: nextQ || undefined,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            node: nextNode || undefined,
            limit: TOUCHED_PAGE_SIZE,
            offset: 0,
          };
          const res = await api.querySessionGraph<SessionGraphTouchedResponse>(request);
          if (feedGenRef.current !== gen) return;
          setRecallCards(null);
          setHits(null);
          const files = Array.isArray(res.files) ? res.files : [];
          const { added, next, retry: retryPage, pauseReason } = readFeedPage(request, res, files);
          feedCursor.current = next;
          feedRetryPage.current = pauseReason ? retryPage : null;
          setResultsPauseReason(pauseReason);
          setTouchedFiles(added);
          setTotalHits(typeof res?.total === "number" ? res.total : 0);
          setTruncated(next !== null);
        } catch (err) {
          if (feedGenRef.current !== gen) return;
          setErrorMsg(err instanceof Error ? err.message : String(err));
          setTouchedFiles([]);
          setTotalHits(0);
          setTruncated(false);
        } finally {
          if (feedGenRef.current === gen) setSearching(false);
        }
        return;
      }

      const effectiveRecallErrorsQuery =
        nextMode === "recall" && nextErrorsOnly && !nextQ ? "error failed 报错" : nextQ;

      if (!effectiveRecallErrorsQuery) {
        feedGenRef.current += 1;
        setActiveQuery("");
        setRecallCards(null);
        setHits(null);
        setTouchedFiles(null);
        setRecallTotalChars(0);
        setRecallEstimatedTokens(0);
        setRecallDegraded(false);
        setRecallRemoteErrors([]);
        setTotalHits(0);
        setTruncated(false);
        setErrorMsg(null);
        setSearching(false);
        setLoadingMoreResults(false);
        void loadRecentTimeline(nextSource, nextWorkspace, nextRange, nextNode);
        return;
      }

      const gen = ++feedGenRef.current;
      setSearching(true);
      setLoadingMoreResults(false);
      setErrorMsg(null);
      setActiveQuery(nextQ || effectiveRecallErrorsQuery);
      if (opts?.recordHistory !== false && nextQ) {
        pushRecentSearch(nextQ);
      }

      try {
        if (nextMode === "recall") {
          const request: SessionGraphQueryRequest = {
            operation: "recall",
            query: effectiveRecallErrorsQuery,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            has_errors: nextErrorsOnly ? true : undefined,
            node: nextNode || undefined,
            limit: RECALL_PAGE_SIZE,
            offset: 0,
          };
          const res = await api.querySessionGraph<SessionGraphRecallResponse>(request);
          if (feedGenRef.current !== gen) return;
          const { added: cards, next, retry: retryPage, pauseReason } = readFeedPage(
            request,
            res,
            Array.isArray(res.cards) ? res.cards : []
          );
          feedCursor.current = next;
          feedRetryPage.current = pauseReason ? retryPage : null;
          setResultsPauseReason(pauseReason);
          setHits(null);
          setTouchedFiles(null);
          setRecallCards(cards);
          setRecallTotalChars(typeof res?.totalChars === "number" ? res.totalChars : 0);
          setRecallEstimatedTokens(
            typeof res?.estimatedTokens === "number" ? res.estimatedTokens : 0
          );
          setRecallDegraded(Boolean(res?.degraded));
          setRecallRemoteErrors(Array.isArray(res?.remoteErrors) ? res.remoteErrors : []);
          setTotalHits(typeof res?.total === "number" ? res.total : cards.length);
          setTruncated(next !== null);

          if (cards.length > 0 && window.innerWidth > 1020) {
            const first = cards[0];
            void fetchInspector({
              rowKey: feedRowKey(first, nextNode),
              sessionId: first.sessionId,
              source: first.source,
              title: first.title || t.sessiongraph.untitledSession,
              workspace: first.workspace,
              aroundSeq: Math.floor((first.startSeq + first.endSeq) / 2),
              anchorStartSeq: first.startSeq,
              anchorEndSeq: first.endSeq,
              node: resolveTargetNode(first, nextNode),
            });
          } else if (cards.length === 0) {
            handleCloseInspector();
          }
        } else {
          const request: SessionGraphQueryRequest = {
            operation: "search",
            query: nextQ,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            kinds: nextRole ? [nextRole] : undefined,
            node: nextNode || undefined,
            limit: SEARCH_PAGE_SIZE,
            offset: 0,
            dedupe_by_session: true,
          };
          const res = await api.querySessionGraph<SessionGraphSearchResponse>(request);
          if (feedGenRef.current !== gen) return;
          const { added: found, next, retry: retryPage, pauseReason } = readFeedPage(
            request,
            res,
            Array.isArray(res.hits) ? res.hits : []
          );
          feedCursor.current = next;
          feedRetryPage.current = pauseReason ? retryPage : null;
          setResultsPauseReason(pauseReason);
          setRecallCards(null);
          setTouchedFiles(null);
          setRecallTotalChars(0);
          setRecallEstimatedTokens(0);
          setRecallDegraded(false);
          setRecallRemoteErrors([]);
          setHits(found);
          setTotalHits(typeof res?.total === "number" ? res.total : found.length);
          setTruncated(next !== null);

          if (found.length > 0 && window.innerWidth > 1020) {
            const first = found[0];
            void fetchInspector({
              rowKey: feedRowKey(first, nextNode),
              sessionId: first.sessionId,
              source: first.source,
              title: first.title || t.sessiongraph.untitledSession,
              workspace: first.workspace,
              aroundSeq: first.seq,
              anchorStartSeq: first.seq,
              anchorEndSeq: first.seq,
              node: resolveTargetNode(first, nextNode),
            });
          } else if (found.length === 0) {
            handleCloseInspector();
          }
        }
      } catch (err) {
        if (feedGenRef.current !== gen) return;
        setErrorMsg(err instanceof Error ? err.message : String(err));
        if (nextMode === "recall") {
          setHits(null);
          setTouchedFiles(null);
          setRecallCards([]);
        } else {
          setRecallCards(null);
          setTouchedFiles(null);
          setHits([]);
        }
        setTotalHits(0);
        setTruncated(false);
      } finally {
        if (feedGenRef.current === gen) setSearching(false);
      }
    },
    [
      errorsOnly,
      fetchInspector,
      handleCloseInspector,
      loadRecentTimeline,
      nodeFilter,
      pushRecentSearch,
      query,
      roleFilter,
      searchMode,
      sourceFilter,
      t.sessiongraph.untitledSession,
      timeRange,
      workspaceFilter,
    ]
  );

  // List pagination (`offset`) for recall, search, and touched
  const handleLoadMoreResults = useCallback(async (retry = false) => {
    const page = retry ? feedRetryPage.current : feedCursor.current;
    if (!online || searching || loadingMoreResults || !page || pendingFeed.current === page) return;
    const { request } = page;
    pendingFeed.current = page;
    setLoadingMoreResults(true);
    setErrorMsg(null);
    try {
      const res = await api.querySessionGraph<
        SessionGraphTouchedResponse | SessionGraphRecallResponse | SessionGraphSearchResponse
      >(request);
      const activePage = retry ? feedRetryPage.current : feedCursor.current;
      if (activePage !== page) return;

      // Only commit a cursor after its response has been accepted for this query.
      if (request.operation === "touched" && "files" in res && Array.isArray(res.files)) {
        const pageResult = readFeedPage(request, res, res.files, page);
        feedCursor.current = pageResult.next;
        feedRetryPage.current = pageResult.pauseReason ? pageResult.retry : null;
        setResultsPauseReason(pageResult.pauseReason);
        setTouchedFiles(prev => [...(prev ?? []), ...pageResult.added]);
      } else if (request.operation === "recall" && "cards" in res && Array.isArray(res.cards)) {
        const pageResult = readFeedPage(request, res, res.cards, page);
        feedCursor.current = pageResult.next;
        feedRetryPage.current = pageResult.pauseReason ? pageResult.retry : null;
        setResultsPauseReason(pageResult.pauseReason);
        setRecallCards(prev => [...(prev ?? []), ...pageResult.added]);
        setRecallTotalChars((prev) => prev + (res?.totalChars ?? 0));
        setRecallEstimatedTokens((prev) => prev + (res?.estimatedTokens ?? 0));
      } else if (request.operation === "search" && "hits" in res && Array.isArray(res.hits)) {
        const pageResult = readFeedPage(request, res, res.hits, page);
        feedCursor.current = pageResult.next;
        feedRetryPage.current = pageResult.pauseReason ? pageResult.retry : null;
        setResultsPauseReason(pageResult.pauseReason);
        setHits(prev => [...(prev ?? []), ...pageResult.added]);
      } else {
        throw new Error(t.sessiongraph.feedPageUnsupported);
      }
      if (typeof res?.total === "number") setTotalHits(res.total);
      setTruncated(feedCursor.current !== null);
    } catch (err) {
      if (feedCursor.current === page) setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      if (pendingFeed.current === page) {
        pendingFeed.current = null;
        setLoadingMoreResults(false);
      }
    }
  }, [loadingMoreResults, online, searching, t.sessiongraph.feedPageUnsupported]);

  // Keyboard shortcuts: Cmd/Ctrl+K focus, Up/Down navigate cards, Esc close/clear
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (sharePayload) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }

      const targetTag = (e.target as HTMLElement | null)?.tagName;
      const inInput = targetTag === "INPUT" || targetTag === "TEXTAREA" || targetTag === "SELECT";

      if (e.key === "Escape") {
        if (selected) {
          handleCloseInspector();
        } else if (inInput && query) {
          setQuery("");
          void runSearch({ query: "", recordHistory: false });
        }
        return;
      }

      if (inInput) return;
      if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;

      const delta = e.key === "ArrowDown" ? 1 : -1;
      if (recallCards && recallCards.length > 0) {
        const keys = recallCards.map(card => feedRowKey(card, nodeFilter));
        const curIdx = selected ? keys.indexOf(selected.rowKey) : -1;
        const nextIdx =
          curIdx === -1 ? 0 : (curIdx + delta + recallCards.length) % recallCards.length;
        e.preventDefault();
        handleSelectRecallCard(recallCards[nextIdx], keys[nextIdx]);
      } else if (hits && hits.length > 0) {
        const keys = hits.map(hit => feedRowKey(hit, nodeFilter));
        const curIdx = selected ? keys.indexOf(selected.rowKey) : -1;
        const nextIdx = curIdx === -1 ? 0 : (curIdx + delta + hits.length) % hits.length;
        e.preventDefault();
        handleSelectHit(hits[nextIdx], keys[nextIdx]);
      } else if (!activeQuery && searchMode !== "touched" && recentSessions.length > 0) {
        const keys = recentSessions.map(session => feedRowKey(session, nodeFilter));
        const curIdx = selected ? keys.indexOf(selected.rowKey) : -1;
        const nextIdx =
          curIdx === -1 ? 0 : (curIdx + delta + recentSessions.length) % recentSessions.length;
        e.preventDefault();
        handleSelectRecent(recentSessions[nextIdx]);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    activeQuery,
    handleCloseInspector,
    handleSelectHit,
    handleSelectRecallCard,
    handleSelectRecent,
    hits,
    nodeFilter,
    query,
    recallCards,
    recentSessions,
    runSearch,
    searchMode,
    selected,
    sharePayload,
  ]);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void runSearch({ recordHistory: true });
  };

  const handleModeChange = (nextMode: SearchMode) => {
    if (nextMode === searchMode) return;
    recentRetryPage.current = null;
    feedRetryPage.current = null;
    setRecentPauseReason(null);
    setResultsPauseReason(null);
    setInspectorContinuationError(null);
    setSearchMode(nextMode);
    if (nextMode === "touched") {
      void runSearch({ mode: "touched", query, recordHistory: false });
    } else if (query.trim()) {
      void runSearch({ mode: nextMode, query, recordHistory: false });
    } else if (nextMode === "recall" && errorsOnly) {
      void runSearch({ mode: "recall", query: "", hasErrors: true, recordHistory: false });
    } else {
      feedGenRef.current++;
      feedCursor.current = null;
      setSearching(false);
      setLoadingMoreResults(false);
      setTouchedFiles(null);
      setActiveQuery("");
      setRecallCards(null);
      setHits(null);
      setTruncated(false);
    }
  };

  const handleTraceFile = (filePath: string) => {
    const keyword = shortBaseName(filePath);
    setQuery(keyword);
    setSearchMode("touched");
    void runSearch({ query: keyword, mode: "touched", recordHistory: true });
  };

  const handleSourceChange = (nextSource: string) => {
    setSourceFilter(nextSource);
    if (activeQuery || errorsOnly || searchMode === "touched") {
      void runSearch({ source: nextSource, recordHistory: false });
    }
  };

  const handleWorkspaceChange = (nextWs: string) => {
    setWorkspaceFilter(nextWs);
    if (activeQuery || errorsOnly || searchMode === "touched") {
      void runSearch({ workspace: nextWs, recordHistory: false });
    }
  };

  const handleTimeRangeChange = (nextRange: TimeRangeKey) => {
    if (nextRange === timeRange) return;
    setTimeRange(nextRange);
    if (activeQuery || errorsOnly || searchMode === "touched") {
      void runSearch({ range: nextRange, recordHistory: false });
    }
  };

  function switchNode(filter: string) {
    const previous = nodeScopeRef.current;
    if (filter === previous.filter) return false;
    const scope = { filter, generation: previous.generation + 1 };
    // Invalidate synchronously, including a round trip batched into one render.
    nodeScopeRef.current = scope;
    setNodeScope(scope);
    metaGenRef.current += 1;
    errorsGenRef.current += 1;
    timelineGenRef.current += 1;
    feedGenRef.current += 1;
    recentCursor.current = null;
    recentRetryPage.current = null;
    feedCursor.current = null;
    feedRetryPage.current = null;
    setRecentPauseReason(null);
    setResultsPauseReason(null);
    setInspectorContinuationError(null);
    handleCloseInspector();
    filesCacheRef.current.clear();
    traceCacheRef.current.clear();

    setSharePayload(null);
    setSendToast(null);
    setCopiedKey(null);
    setStatus(null);
    setWorkspaces([]);
    setRecentErrors([]);
    setRecentErrorsLoading(false);
    setRecentSessions([]);
    setRecentTruncated(false);
    setLoadingRecent(false);
    setLoadingMoreRecent(false);
    setRecallCards(null);
    setRecallTotalChars(0);
    setRecallEstimatedTokens(0);
    setRecallDegraded(false);
    setRecallRemoteErrors([]);
    setHits(null);
    setTouchedFiles(null);
    setTotalHits(0);
    setTruncated(false);
    setSearching(false);
    setLoadingMoreResults(false);
    setErrorMsg(null);
    setReindexing(false);
    setReindexNotice(null);
    return true;
  }

  const isCurrentNode = () => nodeScopeRef.current === nodeScope;
  const handleShareMemory = (payload: ShareMemoryPayload) => {
    if (isCurrentNode()) setSharePayload(payload);
  };

  const handleNodeChange = (nextNode: string) => {
    if (!switchNode(nextNode)) return;
    if (activeQuery || errorsOnly || searchMode === "touched") {
      void runSearch({ node: nextNode, recordHistory: false });
    }
  };

  const handleRoleChange = (nextRole: string) => {
    setRoleFilter(nextRole);
    if (activeQuery && searchMode === "search") {
      void runSearch({ role: nextRole, mode: "search", recordHistory: false });
    }
  };

  const handleErrorsOnlyChange = (nextErrorsOnly: boolean) => {
    setErrorsOnly(nextErrorsOnly);
    void runSearch({ hasErrors: nextErrorsOnly, mode: "recall", recordHistory: false });
  };

  const handleResetFilters = () => {
    setSourceFilter("");
    setWorkspaceFilter("");
    setTimeRange("all");
    switchNode("local");
    setRoleFilter("");
    setErrorsOnly(false);
    if (activeQuery || errorsOnly || searchMode === "touched") {
      void runSearch({
        source: "",
        workspace: "",
        range: "all",
        node: "local",
        role: "",
        hasErrors: false,
        recordHistory: false,
      });
    }
  };

  const handleClearQuery = () => {
    setQuery("");
    if (searchMode === "touched") {
      void runSearch({ query: "", mode: "touched", recordHistory: false });
    } else {
      void runSearch({ query: "", recordHistory: false });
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
        node: nodeFilter.trim() || undefined,
      });
      if (!isCurrentNode()) return;
      filesCacheRef.current.clear();
      traceCacheRef.current.clear();
      setReindexNotice(
        fmt(t.sessiongraph.reindexDone, {
          discovered: report.discovered ?? 0,
          added: report.added ?? 0,
          updated: report.updated ?? 0,
          skipped: report.skipped ?? 0,
          elapsed: report.elapsedMs ?? 0,
        })
      );
      await loadMeta(nodeFilter);
      if (!isCurrentNode()) return;
      if (activeQuery || errorsOnly || searchMode === "touched") {
        await runSearch({ recordHistory: false });
      } else {
        await loadRecentTimeline(sourceFilter, workspaceFilter, timeRange, nodeFilter);
      }
    } catch (err) {
      if (!isCurrentNode()) return;
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      if (isCurrentNode()) setReindexing(false);
    }
  };

  // Upward L3 pagination (`before_seq: prevSeq`) with scroll-position preservation
  const handleLoadEarlierWindow = useCallback(async () => {
    if (
      !selected ||
      !inspectorData ||
      inspectorData.prevSeq == null ||
      inspectorLoading ||
      inspectorLoadingEarlier
    ) {
      return;
    }
    const gen = inspectorGenRef.current;
    const prevSeq = inspectorData.prevSeq;
    const container = inspectorScrollRef.current;
    const prevScrollHeight = container?.scrollHeight ?? 0;
    const prevScrollTop = container?.scrollTop ?? 0;

    setInspectorLoadingEarlier(true);
    setInspectorError(null);
    try {
      const earlier = await api.querySessionGraph<SessionGraphSessionResponse>({
        operation: "session",
        session_id: selected.sessionId,
        // prevSeq is the greatest preceding sequence. before_seq is exclusive.
        before_seq: prevSeq + 1,
        fold_tools: inspectorFoldTools,
        max_chars: budgetChars,
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      setInspectorData(prev => prev && mergeInspectorWindow(prev, earlier, "earlier", prevSeq, budgetChars));
      window.requestAnimationFrame(() => {
        if (inspectorGenRef.current !== gen) return;
        const el = inspectorScrollRef.current;
        if (!el) return;
        const deltaHeight = el.scrollHeight - prevScrollHeight;
        el.scrollTop = prevScrollTop + Math.max(0, deltaHeight);
      });
    } catch (err) {
      if (inspectorGenRef.current !== gen) return;
      setInspectorError(err instanceof Error ? err.message : String(err));
    } finally {
      if (inspectorGenRef.current === gen) setInspectorLoadingEarlier(false);
    }
  }, [
    budgetChars,
    inspectorData,
    inspectorFoldTools,
    inspectorLoading,
    inspectorLoadingEarlier,
    selected,
  ]);

  // Downward L3 pagination (fixes P0 deadlock + P0 budgetChars===0 overwrite)
  const handleLoadMoreWindow = useCallback(async () => {
    if (
      !selected ||
      !inspectorData ||
      !inspectorData.truncated ||
      inspectorData.nextSeq == null ||
      inspectorLoading ||
      inspectorLoadingMore
    ) {
      return;
    }
    const gen = inspectorGenRef.current;
    const nextSeq = inspectorData.nextSeq;
    const endSeq = computeLoadMoreEndSeq(selected, inspectorData, nextSeq);
    setInspectorLoadingMore(true);
    setInspectorError(null);
    setInspectorContinuationError(null);
    try {
      const more = await api.querySessionGraph<SessionGraphSessionResponse>({
        operation: "session",
        session_id: selected.sessionId,
        start_seq: nextSeq,
        end_seq: endSeq,
        fold_tools: inspectorFoldTools,
        max_chars: budgetChars,
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      const continuationStalled = isInspectorContinuationStalled(
        more,
        nextSeq,
        inspectorData.window.boundedEndSeq ?? more.window.boundedEndSeq,
      );
      setInspectorData(prev => prev && mergeInspectorWindow(prev, more, "more", nextSeq, budgetChars));
      setInspectorContinuationError(
        continuationStalled ? t.sessiongraph.inspectorContinuationPaused : null,
      );
    } catch (err) {
      if (inspectorGenRef.current !== gen) return;
      setInspectorError(err instanceof Error ? err.message : String(err));
    } finally {
      if (inspectorGenRef.current === gen) setInspectorLoadingMore(false);
    }
  }, [
    budgetChars,
    inspectorData,
    inspectorFoldTools,
    inspectorLoading,
    inspectorLoadingMore,
    selected,
    t.sessiongraph.inspectorContinuationPaused,
  ]);

  const handleToggleRawEvent = useCallback(
    async (entryKey: string, eventSeq: number, forceRetry = false) => {
      if (!selected) return;
      const existing = expandedEvents[entryKey];
      if (!forceRetry && existing?.open) {
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: { ...prev[entryKey], open: false },
        }));
        return;
      }
      if (existing?.loading) return;
      if (!forceRetry && existing?.event) {
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: { ...prev[entryKey], open: true },
        }));
        return;
      }

      const gen = inspectorGenRef.current;
      setExpandedEvents((prev) => ({
        ...prev,
        [entryKey]: { open: true, loading: true, error: null, event: null },
      }));
      try {
        const res = await api.querySessionGraph<SessionGraphEventResponse>({
          operation: "event",
          session_id: selected.sessionId,
          seq: eventSeq,
          node: selected.node,
        });
        if (inspectorGenRef.current !== gen) return;
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: { open: true, loading: false, error: null, event: res.event },
        }));
      } catch (err) {
        if (inspectorGenRef.current !== gen) return;
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: {
            open: true,
            loading: false,
            error: err instanceof Error ? err.message : String(err),
            event: null,
          },
        }));
      }
    },
    [expandedEvents, selected]
  );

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

  const workspaceOptions: DropdownOption[] = useMemo(
    () => [
      { value: "", label: t.sessiongraph.workspaceAll },
      ...workspaces.map((ws) => ({
        value: ws.workspace,
        label: `${shortBaseName(ws.workspace)} (${ws.sessions})`,
      })),
    ],
    [t.sessiongraph.workspaceAll, workspaces]
  );

  const nodeOptions: DropdownOption[] = useMemo(
    () => [
      { value: "local", label: t.sessiongraph.nodeLocal },
      ...(remoteHubs.length > 0 ? [{ value: "all", label: t.sessiongraph.nodeAll }] : []),
      ...remoteHubs
        .filter((h) => h.enabled)
        .map((h) => ({
          value: h.id,
          label: `${h.display_name} (${h.peer_prefix})`,
        })),
    ],
    [remoteHubs, t.sessiongraph.nodeAll, t.sessiongraph.nodeLocal]
  );

  const sourceStats = useMemo(
    () => (status?.bySource && status.bySource.length > 0 ? status.bySource : []),
    [status?.bySource]
  );

  const totalSourceSessions = useMemo(
    () => sourceStats.reduce((acc, s) => acc + s.sessions, 0),
    [sourceStats]
  );

  const topWorkspaces = useMemo(() => workspaces.slice(0, 8), [workspaces]);

  const hasActiveFilters = Boolean(
    sourceFilter ||
      workspaceFilter ||
      timeRange !== "all" ||
      nodeFilter !== "local" ||
      roleFilter ||
      errorsOnly
  );

  return (
    <div className={`gm-shell ${selected ? "has-selection" : ""}`}>
      {(sync.running || sync.phase === "error") && (
        <div className="gm-sync-progress">
          <IndexProgress sync={sync} />
        </div>
      )}
      <MemoryCommandDeck
        online={online}
        query={query}
        searchMode={searchMode}
        sourceFilter={sourceFilter}
        workspaceFilter={workspaceFilter}
        timeRange={timeRange}
        nodeFilter={nodeFilter}
        roleFilter={roleFilter}
        errorsOnly={errorsOnly}
        hasActiveFilters={hasActiveFilters}
        hasWorkspaces={workspaces.length > 0}
        hasRemoteHubs={remoteHubs.length > 0}
        sourceOptions={sourceOptions}
        workspaceOptions={workspaceOptions}
        nodeOptions={nodeOptions}
        status={status}
        searching={searching}
        reindexing={reindexing}
        reindexNotice={reindexNotice}
        errorMsg={errorMsg}
        searchInputRef={searchInputRef}
        onQueryChange={setQuery}
        onClearQuery={handleClearQuery}
        onSubmit={handleSubmit}
        onModeChange={handleModeChange}
        onSourceChange={handleSourceChange}
        onWorkspaceChange={handleWorkspaceChange}
        onTimeRangeChange={handleTimeRangeChange}
        onNodeChange={handleNodeChange}
        onRoleChange={handleRoleChange}
        onErrorsOnlyChange={handleErrorsOnlyChange}
        onResetFilters={handleResetFilters}
        onOpenWizard={onOpenWizard}
        onReindex={() => void handleReindex()}
        onDismissNotice={() => {
          setErrorMsg(null);
          setReindexNotice(null);
        }}
        entryKindLabel={entryKindLabel}
      />

      <div className="gm-workbench">
        <MemoryFeed
          online={online}
          status={status}
          searchMode={searchMode}
          activeQuery={activeQuery}
          sourceFilter={sourceFilter}
          nodeFilter={nodeFilter}
          workspaceFilter={workspaceFilter}
          recentSearches={recentSearches}
          sourceStats={sourceStats}
          totalSourceSessions={totalSourceSessions}
          topWorkspaces={topWorkspaces}
          recentSessions={recentSessions}
          recentTruncated={recentTruncated}
          loadingRecent={loadingRecent}
          loadingMoreRecent={loadingMoreRecent}
          recentPauseReason={recentPauseReason}
          recallCards={recallCards}
          recallTotalChars={recallTotalChars}
          recallEstimatedTokens={recallEstimatedTokens}
          recallDegraded={recallDegraded}
          recallRemoteErrors={recallRemoteErrors}
          hits={hits}
          touchedFiles={touchedFiles}
          totalHits={totalHits}
          truncated={truncated}
          searching={searching}
          loadingMoreResults={loadingMoreResults}
          resultsPauseReason={resultsPauseReason}
          selected={selected}
          copiedKey={copiedKey}
          onOpenWizard={onOpenWizard}
          onQuickQuery={(sample, mode) => {
            setQuery(sample);
            setSearchMode(mode);
            void runSearch({ query: sample, mode, recordHistory: true });
          }}
          onClearHistory={handleClearHistory}
          onSourceChange={handleSourceChange}
          onWorkspaceChange={handleWorkspaceChange}
          onSelectRecent={handleSelectRecent}
          onLoadMoreRecent={(retry) =>
            void loadRecentTimeline(
              sourceFilter,
              workspaceFilter,
              timeRange,
              nodeFilter,
              true,
              Boolean(retry)
            )
          }
          onSelectRecallCard={handleSelectRecallCard}
          onSelectHit={handleSelectHit}
          onSelectSessionById={(sid) => handleSelectSessionById(sid)}
          onLoadMoreResults={(retry) => void handleLoadMoreResults(Boolean(retry))}
          onTraceFile={handleTraceFile}
          onCopyText={(k, v) => void copyText(k, v)}
          onShareMemory={handleShareMemory}
          sourceLabel={sourceLabel}
          entryKindLabel={entryKindLabel}
        />

        <aside className="gm-inspector-pane">
          {!selected ? (
            <MemoryDashboard
              status={status}
              sourceStats={sourceStats}
              totalSourceSessions={totalSourceSessions}
              sourceFilter={sourceFilter}
              recentErrors={recentErrors}
              recentErrorsLoading={recentErrorsLoading}
              onSourceChange={handleSourceChange}
              onSelectErrorCard={(card) =>
                handleSelectRecallCard(
                  card,
                  feedRowKey(card, nodeFilter),
                )
              }
              sourceLabel={sourceLabel}
            />
          ) : (
            <MemoryInspector
              online={online}
              selected={selected}
              activeQuery={activeQuery}
              inspectorTab={inspectorTab}
              windowTurns={windowTurns}
              budgetChars={budgetChars}
              inspectorFoldTools={inspectorFoldTools}
              inspectorLoading={inspectorLoading}
              inspectorLoadingMore={inspectorLoadingMore}
              inspectorLoadingEarlier={inspectorLoadingEarlier}
              inspectorError={inspectorError}
              inspectorContinuationError={inspectorContinuationError}
              inspectorData={inspectorData}
              expandedEvents={expandedEvents}
              sessionFiles={sessionFiles}
              sessionFilesLoading={sessionFilesLoading}
              sessionTrace={sessionTrace}
              sessionTraceLoading={sessionTraceLoading}
              copiedKey={copiedKey}
              inspectorScrollRef={inspectorScrollRef}
              onTabChange={handleInspectorTabChange}
              onClose={handleCloseInspector}
              onRefetch={(opts) => void fetchInspector(selected, opts)}
              onReloadWindow={handleReloadWindow}
              onLoadEarlier={() => void handleLoadEarlierWindow()}
              onLoadMore={() => void handleLoadMoreWindow()}
              onJumpToAnchor={() => scrollToAnchor(true)}
              onToggleRawEvent={(k, seq, retry) => void handleToggleRawEvent(k, seq, retry)}
              onCopyText={(k, v) => void copyText(k, v)}
              onTraceFile={handleTraceFile}
              onSelectSessionById={handleSelectSessionById}
              onShareMemory={handleShareMemory}
              sourceLabel={sourceLabel}
              entryKindLabel={entryKindLabel}
            />
          )}
        </aside>
      </div>

      <SendMemoryDialog
        key={nodeScope.generation}
        isCurrent={isCurrentNode}
        open={sharePayload !== null}
        payload={sharePayload}
        rooms={rooms}
        peers={peers}
        onClose={() => setSharePayload(null)}
        onSent={showSendToast}
      />

      {sendToast && (
        <div className="gm-toast" role="status">
          <CheckCircle2 size={15} className="gm-toast-icon" />
          <span className="gm-toast-text">
            {fmt(t.sessiongraph.sendToastSent, { target: sendToast.targetLabel })}
          </span>
          {onNavigateToRoom && (
            <button
              type="button"
              className="btn btn-sm btn-primary gm-toast-action"
              onClick={() => {
                const rid = sendToast.roomId;
                setSendToast(null);
                onNavigateToRoom(rid);
              }}
            >
              <span>{t.sessiongraph.sendToastOpenRoom}</span>
              <ArrowRight size={12} />
            </button>
          )}
          <button
            type="button"
            className="gm-notice-close"
            onClick={() => setSendToast(null)}
            aria-label={t.sessiongraph.sendCloseBtn}
          >
            <X size={13} />
          </button>
        </div>
      )}
    </div>
  );
};
