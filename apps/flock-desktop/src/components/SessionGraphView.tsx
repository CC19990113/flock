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
import { MemoryCommandDeck } from "./memory/MemoryCommandDeck";
import { MemoryDashboard } from "./memory/MemoryDashboard";
import { MemoryFeed } from "./memory/MemoryFeed";
import { MemoryInspector } from "./memory/MemoryInspector";
import { SendMemoryDialog } from "./memory/SendMemoryDialog";
import {
  buildSessionCacheKey,
  computeLoadMoreEndSeq,
  computeSince,
  dedupeByKey,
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

interface SessionGraphViewProps {
  online: boolean;
  syncing?: boolean;
  onOpenWizard?: () => void;
  remoteHubs?: RemoteHubSummary[];
  rooms?: Room[];
  peers?: PeerStatusSummary[];
  onNavigateToRoom?: (roomId: string) => void;
}

export const SessionGraphView: React.FC<SessionGraphViewProps> = ({
  online,
  syncing,
  onOpenWizard,
  remoteHubs = [],
  rooms = [],
  peers = [],
  onNavigateToRoom,
}) => {
  const { t } = usePreferences();

  const [query, setQuery] = useState("");
  const [activeQuery, setActiveQuery] = useState("");
  const [searchMode, setSearchMode] = useState<SearchMode>("recall");
  const [sourceFilter, setSourceFilter] = useState<string>("");
  const [workspaceFilter, setWorkspaceFilter] = useState<string>("");
  const [timeRange, setTimeRange] = useState<TimeRangeKey>("all");
  const [nodeFilter, setNodeFilter] = useState<string>("local");
  const [roleFilter, setRoleFilter] = useState<string>("");
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [recentSearches, setRecentSearches] = useState<string[]>(() => loadRecentSearches());

  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [workspaces, setWorkspaces] = useState<SessionGraphWorkspaceStat[]>([]);
  const [recentSessions, setRecentSessions] = useState<SessionGraphTimelineSession[]>([]);
  const [recentTruncated, setRecentTruncated] = useState(false);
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
    let copied = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(value);
        copied = true;
      }
    } catch {
      // Fallback below
    }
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
    void loadMeta(nodeFilter);
  }, [loadMeta, nodeFilter, syncing]);

  const loadRecentTimeline = useCallback(
    async (
      src: string,
      ws: string,
      range: TimeRangeKey,
      node: string,
      offset = 0,
      append = false
    ) => {
      if (!online || !status?.indexed) return;
      const gen = ++timelineGenRef.current;
      if (append) setLoadingMoreRecent(true);
      else setLoadingRecent(true);
      try {
        const res = await api.querySessionGraph<SessionGraphTimelineResponse>({
          operation: "timeline",
          source: src.trim() || undefined,
          workspace: ws.trim() || undefined,
          since: computeSince(range),
          node: node.trim() || undefined,
          limit: TIMELINE_PAGE_SIZE,
          offset,
        });
        if (timelineGenRef.current !== gen) return;
        const list = Array.isArray(res?.sessions) ? res.sessions : [];
        setRecentSessions((prev) =>
          append
            ? dedupeByKey([...prev, ...list], (s) => `${s.source}:${s.sessionId}`)
            : list
        );
        setRecentTruncated(Boolean(res?.truncated));
      } catch {
        if (timelineGenRef.current !== gen) return;
        if (!append) {
          setRecentSessions([]);
          setRecentTruncated(false);
        }
      } finally {
        if (timelineGenRef.current === gen) {
          setLoadingRecent(false);
          setLoadingMoreRecent(false);
        }
      }
    },
    [online, status?.indexed]
  );

  useEffect(() => {
    if (!activeQuery && !errorsOnly && searchMode !== "touched" && status?.indexed && online) {
      void loadRecentTimeline(sourceFilter, workspaceFilter, timeRange, nodeFilter, 0, false);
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
            window.requestAnimationFrame(() => scrollToAnchor(false));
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
    setSelected(null);
    setInspectorData(null);
    setInspectorError(null);
    setInspectorLoading(false);
    setInspectorLoadingMore(false);
    setInspectorLoadingEarlier(false);
    setExpandedEvents({});
    setSessionFiles(null);
    setSessionTrace(null);
    setSessionFilesLoading(false);
    setSessionTraceLoading(false);
  }, []);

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
        rowKey: `recent:${sess.source}:${sess.sessionId}`,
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

      if (nextMode === "touched") {
        const gen = ++feedGenRef.current;
        setSearching(true);
        setLoadingMoreResults(false);
        setErrorMsg(null);
        setActiveQuery(nextQ);
        if (opts?.recordHistory && nextQ) pushRecentSearch(nextQ);
        try {
          const res = await api.querySessionGraph<SessionGraphTouchedResponse>({
            operation: "touched",
            query: nextQ || undefined,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            node: nextNode || undefined,
            limit: TOUCHED_PAGE_SIZE,
            offset: 0,
          });
          if (feedGenRef.current !== gen) return;
          setRecallCards(null);
          setHits(null);
          setTouchedFiles(Array.isArray(res?.files) ? res.files : []);
          setTotalHits(typeof res?.total === "number" ? res.total : 0);
          setTruncated(Boolean(res?.truncated));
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
        void loadRecentTimeline(nextSource, nextWorkspace, nextRange, nextNode, 0, false);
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
          const res = await api.querySessionGraph<SessionGraphRecallResponse>({
            operation: "recall",
            query: effectiveRecallErrorsQuery,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            has_errors: nextErrorsOnly ? true : undefined,
            node: nextNode || undefined,
            limit: RECALL_PAGE_SIZE,
            offset: 0,
          });
          if (feedGenRef.current !== gen) return;
          const cards = Array.isArray(res?.cards) ? res.cards : [];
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
          setTruncated(Boolean(res?.truncated));

          if (cards.length > 0 && window.innerWidth > 1020) {
            const first = cards[0];
            void fetchInspector({
              rowKey: `recall:${first.source}:${first.sessionId}:${first.chunkIdx}:${first.startSeq}:0`,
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
          const res = await api.querySessionGraph<SessionGraphSearchResponse>({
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
          });
          if (feedGenRef.current !== gen) return;
          const found = Array.isArray(res?.hits) ? res.hits : [];
          setRecallCards(null);
          setTouchedFiles(null);
          setRecallTotalChars(0);
          setRecallEstimatedTokens(0);
          setRecallDegraded(false);
          setRecallRemoteErrors([]);
          setHits(found);
          setTotalHits(typeof res?.total === "number" ? res.total : found.length);
          setTruncated(Boolean(res?.truncated));

          if (found.length > 0 && window.innerWidth > 1020) {
            const first = found[0];
            void fetchInspector({
              rowKey: `hit:${first.source}:${first.sessionId}:${first.seq}:0`,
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
  const handleLoadMoreResults = useCallback(async () => {
    if (!online || searching || loadingMoreResults || !truncated) return;
    const gen = feedGenRef.current;
    setLoadingMoreResults(true);
    setErrorMsg(null);
    const trimmedSource = sourceFilter.trim() || undefined;
    const trimmedWs = workspaceFilter.trim() || undefined;
    const trimmedNode = nodeFilter.trim() || undefined;
    const since = computeSince(timeRange);

    try {
      if (searchMode === "touched" && touchedFiles) {
        const res = await api.querySessionGraph<SessionGraphTouchedResponse>({
          operation: "touched",
          query: activeQuery || undefined,
          source: trimmedSource,
          workspace: trimmedWs,
          since,
          node: trimmedNode,
          limit: TOUCHED_PAGE_SIZE,
          offset: touchedFiles.length,
        });
        if (feedGenRef.current !== gen) return;
        const more = Array.isArray(res?.files) ? res.files : [];
        setTouchedFiles((prev) =>
          dedupeByKey([...(prev ?? []), ...more], (f) => f.path)
        );
        if (typeof res?.total === "number") setTotalHits(res.total);
        setTruncated(more.length > 0 && Boolean(res?.truncated));
      } else if (searchMode === "recall" && recallCards) {
        const res = await api.querySessionGraph<SessionGraphRecallResponse>({
          operation: "recall",
          query: activeQuery,
          source: trimmedSource,
          workspace: trimmedWs,
          since,
          has_errors: errorsOnly ? true : undefined,
          node: trimmedNode,
          limit: RECALL_PAGE_SIZE,
          offset: recallCards.length,
        });
        if (feedGenRef.current !== gen) return;
        const more = Array.isArray(res?.cards) ? res.cards : [];
        setRecallCards((prev) =>
          dedupeByKey(
            [...(prev ?? []), ...more],
            (c) => `${c.source}:${c.sessionId}:${c.chunkIdx}:${c.startSeq}`
          )
        );
        setRecallTotalChars((prev) => prev + (res?.totalChars ?? 0));
        setRecallEstimatedTokens((prev) => prev + (res?.estimatedTokens ?? 0));
        if (typeof res?.total === "number") setTotalHits(res.total);
        setTruncated(more.length > 0 && Boolean(res?.truncated));
      } else if (searchMode === "search" && hits) {
        const res = await api.querySessionGraph<SessionGraphSearchResponse>({
          operation: "search",
          query: activeQuery,
          source: trimmedSource,
          workspace: trimmedWs,
          since,
          kinds: roleFilter ? [roleFilter] : undefined,
          node: trimmedNode,
          limit: SEARCH_PAGE_SIZE,
          offset: hits.length,
          dedupe_by_session: true,
        });
        if (feedGenRef.current !== gen) return;
        const more = Array.isArray(res?.hits) ? res.hits : [];
        setHits((prev) =>
          dedupeByKey(
            [...(prev ?? []), ...more],
            (h) => `${h.source}:${h.sessionId}:${h.seq}`
          )
        );
        if (typeof res?.total === "number") setTotalHits(res.total);
        setTruncated(more.length > 0 && Boolean(res?.truncated));
      }
    } catch (err) {
      if (feedGenRef.current !== gen) return;
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      if (feedGenRef.current === gen) setLoadingMoreResults(false);
    }
  }, [
    activeQuery,
    errorsOnly,
    hits,
    loadingMoreResults,
    nodeFilter,
    online,
    recallCards,
    roleFilter,
    searchMode,
    searching,
    sourceFilter,
    timeRange,
    touchedFiles,
    truncated,
    workspaceFilter,
  ]);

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
        const keys = recallCards.map(
          (c, i) => `recall:${c.source}:${c.sessionId}:${c.chunkIdx}:${c.startSeq}:${i}`
        );
        const curIdx = selected ? keys.indexOf(selected.rowKey) : -1;
        const nextIdx =
          curIdx === -1 ? 0 : (curIdx + delta + recallCards.length) % recallCards.length;
        e.preventDefault();
        handleSelectRecallCard(recallCards[nextIdx], keys[nextIdx]);
      } else if (hits && hits.length > 0) {
        const keys = hits.map((h, i) => `hit:${h.source}:${h.sessionId}:${h.seq}:${i}`);
        const curIdx = selected ? keys.indexOf(selected.rowKey) : -1;
        const nextIdx = curIdx === -1 ? 0 : (curIdx + delta + hits.length) % hits.length;
        e.preventDefault();
        handleSelectHit(hits[nextIdx], keys[nextIdx]);
      } else if (!activeQuery && searchMode !== "touched" && recentSessions.length > 0) {
        const keys = recentSessions.map((s) => `recent:${s.source}:${s.sessionId}`);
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
    setSearchMode(nextMode);
    if (nextMode === "touched") {
      void runSearch({ mode: "touched", query, recordHistory: false });
    } else if (query.trim()) {
      void runSearch({ mode: nextMode, query, recordHistory: false });
    } else if (nextMode === "recall" && errorsOnly) {
      void runSearch({ mode: "recall", query: "", hasErrors: true, recordHistory: false });
    } else {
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

  const handleNodeChange = (nextNode: string) => {
    setNodeFilter(nextNode);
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
    setNodeFilter("local");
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
      if (activeQuery || errorsOnly || searchMode === "touched") {
        await runSearch({ recordHistory: false });
      } else {
        await loadRecentTimeline(sourceFilter, workspaceFilter, timeRange, nodeFilter, 0, false);
      }
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setReindexing(false);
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
        before_seq: prevSeq,
        fold_tools: inspectorFoldTools,
        max_chars: budgetChars,
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      setInspectorData((prev) => {
        if (!prev) return earlier;
        const earlierEntries = Array.isArray(earlier.entries) ? earlier.entries : [];
        const stuckSamePrevSeq =
          earlierEntries.length === 0 && earlier.prevSeq === prevSeq;
        const mergedEntries = dedupeByKey(
          [...earlierEntries, ...prev.entries],
          (e) => String(e.seq)
        );
        const firstSeq =
          mergedEntries.length > 0 ? mergedEntries[0].seq : prev.window.startSeq;
        return {
          ...prev,
          entries: mergedEntries,
          prevSeq: stuckSamePrevSeq ? null : earlier.prevSeq ?? null,
          usedChars: prev.usedChars + (earlier.usedChars ?? 0),
          budgetChars:
            budgetChars === 0 ? 0 : prev.budgetChars + (earlier.budgetChars ?? 0),
          window: {
            ...prev.window,
            startSeq: earlier.window?.startSeq ?? firstSeq ?? prev.window.startSeq,
          },
        };
      });
      window.requestAnimationFrame(() => {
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
      setInspectorData((prev) => {
        if (!prev) return more;
        const moreEntries = Array.isArray(more.entries) ? more.entries : [];
        const stuckSameNextSeq = moreEntries.length === 0 && more.nextSeq === nextSeq;
        const mergedEntries = dedupeByKey(
          [...prev.entries, ...moreEntries],
          (e) => String(e.seq)
        );
        const lastSeq =
          mergedEntries.length > 0
            ? mergedEntries[mergedEntries.length - 1].seq
            : prev.window.endSeq;
        return {
          ...more,
          entries: mergedEntries,
          prevSeq: prev.prevSeq ?? more.prevSeq ?? null,
          truncated: stuckSameNextSeq ? false : Boolean(more.truncated),
          nextSeq: stuckSameNextSeq ? null : more.nextSeq,
          usedChars: prev.usedChars + (more.usedChars ?? 0),
          budgetChars:
            budgetChars === 0 ? 0 : prev.budgetChars + (more.budgetChars ?? 0),
          window: {
            ...prev.window,
            startSeq: prev.window.startSeq,
            endSeq: more.window?.endSeq ?? lastSeq ?? prev.window.endSeq,
            boundedEndSeq: prev.window.boundedEndSeq ?? more.window?.boundedEndSeq ?? null,
          },
        };
      });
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
          value: h.peer_prefix || h.id,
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
          workspaceFilter={workspaceFilter}
          recentSearches={recentSearches}
          sourceStats={sourceStats}
          totalSourceSessions={totalSourceSessions}
          topWorkspaces={topWorkspaces}
          recentSessions={recentSessions}
          recentTruncated={recentTruncated}
          loadingRecent={loadingRecent}
          loadingMoreRecent={loadingMoreRecent}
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
          onLoadMoreRecent={() =>
            void loadRecentTimeline(
              sourceFilter,
              workspaceFilter,
              timeRange,
              nodeFilter,
              recentSessions.length,
              true
            )
          }
          onSelectRecallCard={handleSelectRecallCard}
          onSelectHit={handleSelectHit}
          onSelectSessionById={(sid) => handleSelectSessionById(sid)}
          onLoadMoreResults={() => void handleLoadMoreResults()}
          onTraceFile={handleTraceFile}
          onCopyText={(k, v) => void copyText(k, v)}
          onShareMemory={setSharePayload}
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
                  `dasherr:${card.source}:${card.sessionId}:${card.chunkIdx}:${card.startSeq}`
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
              onLoadEarlier={() => void handleLoadEarlierWindow()}
              onLoadMore={() => void handleLoadMoreWindow()}
              onJumpToAnchor={() => scrollToAnchor(true)}
              onToggleRawEvent={(k, seq, retry) => void handleToggleRawEvent(k, seq, retry)}
              onCopyText={(k, v) => void copyText(k, v)}
              onTraceFile={handleTraceFile}
              onSelectSessionById={handleSelectSessionById}
              onShareMemory={setSharePayload}
              sourceLabel={sourceLabel}
              entryKindLabel={entryKindLabel}
            />
          )}
        </aside>
      </div>

      <SendMemoryDialog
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
