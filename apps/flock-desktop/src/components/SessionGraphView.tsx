import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, ArrowRight, CheckCircle2, Settings2, X } from "lucide-react";
import { api } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type { DropdownOption } from "./Dropdown";
import type {
  PeerStatusSummary,
  RemoteHubSummary,
  Room,
  SessionRef,
  SessionGraphHit,
  SessionGraphWarnings,
  SessionGraphIndexResponse,
  SessionGraphRecallCard,
  SessionGraphRecallResponse,
  SessionGraphRemoteError,
  SessionGraphSessionResponse,
  SessionGraphStatusResponse,
  SessionGraphTimelineSession,
  SessionGraphTouchedFile,
  SessionGraphTouchedResponse,
  SessionGraphTraceResponse,
  SessionGraphWorkspaceStat,
  SessionGraphWorkspacesResponse,
} from "../types";
import {
  appendRows, feedKey, mergeWarnings, readFeedPage, validFile,
  type FeedPage, type FeedRequest, type FeedResponse,
} from "../features/sessiongraph/query/model/feed";
import { validIndexReport } from "../features/sessiongraph/sync/model";
import { syncMessages } from "../features/sessiongraph/sync/view/messages";
import { isItem, validDiagnostics } from "../features/sessiongraph/query/model/results";
import { earlierBoundary, mergeWindow } from "../features/sessiongraph/query/model/preview";
import { MemoryCommandDeck } from "./memory/MemoryCommandDeck";
import { MemoryDashboard, MemoryWarnings } from "./memory/MemoryDashboard";
import { MemoryFeed } from "./memory/MemoryFeed";
import { listIndex } from "./ui/keyboard";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { UiTooltipProvider } from "./ui/Tooltip";
import { memoryError } from "./memory/memoryMessages";
import { MemoryInspector } from "./memory/MemoryInspector";
import { MemoryVaultPanel } from "./memory/MemoryVaultPanel";
import { useModuleActive } from "../features/modules";
import { useSettingsCenter } from "../app/SettingsCenter";
import {
  decodeInspectorEventResponse, decodeInspectorSessionResponse, validSourceStats, validTrace, validWorkspaces,
} from "./memory/inspectorDecoder";
import { SendMemoryDialog } from "./memory/SendMemoryDialog";
import {
  buildSessionCacheKey,
  computeLoadMoreEndSeq,
  computeSince,
  memoryShortcut,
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

function errorText(error: unknown) {
  return (error instanceof Error ? error.message : typeof error === "string" ? error : "") || "Memory request failed";
}

const errorsQuery = "error failed 报错";

interface SendToastState {
  roomId: string;
  targetLabel: string;
}

interface SessionGraphViewProps {
  online: boolean;
  syncing?: boolean;
  completedSyncId?: string;
  onOpenWizard?: () => void;
  remoteHubs?: RemoteHubSummary[];
  rooms?: Room[];
  peers?: PeerStatusSummary[];
  roomsLoading?: boolean;
  roomsError?: string | null;
  peersLoading?: boolean;
  peersError?: string | null;
  existingSessions?: readonly SessionRef[];
  onNavigateToRoom?: (roomId: string) => void;
}

export const SessionGraphView: React.FC<SessionGraphViewProps> = ({
  online,
  syncing,
  completedSyncId,
  onOpenWizard,
  remoteHubs = [],
  rooms = [],
  peers = [],
  roomsLoading, roomsError, peersLoading, peersError, existingSessions,
  onNavigateToRoom,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const { openSettings } = useSettingsCenter();
  const memoryModuleActive = useModuleActive("memory");
  const [vaultOpen, setVaultOpen] = useState(false);
  const [vaultVisited, setVaultVisited] = useState(false);
  const [embeddingRevision, setEmbeddingRevision] = useState(0);
  const invalidateRanking = useCallback(() => setEmbeddingRevision(n => n + 1), []);
  const vaultVisible = memoryModuleActive && vaultOpen;
  useEffect(() => {
    if (!memoryModuleActive && vaultOpen) {
      setVaultOpen(false);
    }
  }, [memoryModuleActive, vaultOpen]);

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
  const [metaError, setMetaError] = useState<string | null>(null);
  const [retryingMeta, setRetryingMeta] = useState(false);
  const [metaRetryError, setMetaRetryError] = useState<string | null>(null);
  const [workspaceWarnings, setWorkspaceWarnings] = useState<SessionGraphWarnings>();
  const [workspaceError, setWorkspaceError] = useState<string | null>(null);
  const [recentErrors, setRecentErrors] = useState<SessionGraphRecallCard[]>([]);
  const [recentErrorsLoading, setRecentErrorsLoading] = useState(false);
  const [dashboardError, setDashboardError] = useState<string | null>(null);
  const [dashboardWarnings, setDashboardWarnings] = useState<SessionGraphWarnings>();

  const [feed, setFeed] = useState<FeedPage>();
  const [revision, setRevision] = useState(0);
  const [searching, setSearching] = useState(false);
  const [loadingMoreResults, setLoadingMoreResults] = useState(false);
  const [feedError, setFeedError] = useState<string | null>(null);
  const [continuationError, setContinuationError] = useState<string | null>(null);
  const [reindexing, setReindexing] = useState(false);
  const rebuilding = useRef(false);
  const [reindexFailures, setReindexFailures] = useState<SessionGraphIndexResponse["failed"]>([]);
  const [reindexNotice, setReindexNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // L3 Inspector state
  const [selected, setSelected] = useState<SelectedTarget | null>(null);
  const [overviewOpen, setOverviewOpen] = useState(false);
  const overviewId = React.useId();
  const canShowOverview = online && !selected && !vaultVisible && memoryModuleActive && nodeFilter === "local";
  const singlePaneOverview = canShowOverview && overviewOpen;
  const [inspectorTab, setInspectorTab] = useState<InspectorTab>("context");
  const [windowTurns, setWindowTurns] = useState<number>(4);
  const [budgetChars, setBudgetChars] = useState<number>(12000);
  const [inspectorFoldTools, setInspectorFoldTools] = useState(true);
  const [inspectorLoading, setInspectorLoading] = useState(false);
  const [inspectorLoadingMore, setInspectorLoadingMore] = useState(false);
  const [inspectorLoadingEarlier, setInspectorLoadingEarlier] = useState(false);
  const [inspectorError, setInspectorError] = useState<string | null>(null);
  const [inspectorData, setInspectorData] = useState<SessionGraphSessionResponse | null>(null);
  const [loadedSettings, setLoadedSettings] = useState<{ foldTools: boolean; turns: number; budget: number }>();
  const [expandedEvents, setExpandedEvents] = useState<Record<string, ExpandedEventState>>({});

  // Lazy-loaded Inspector sub-tab state + caches
  const [sessionFiles, setSessionFiles] = useState<SessionGraphTouchedFile[] | null>(null);
  const [sessionFilesLoading, setSessionFilesLoading] = useState(false);
  const [sessionTrace, setSessionTrace] = useState<SessionGraphTraceResponse | null>(null);
  const [sessionTraceLoading, setSessionTraceLoading] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [traceError, setTraceError] = useState<string | null>(null);
  const filesCacheRef = useRef<Map<string, SessionGraphTouchedFile[]>>(new Map());
  const traceCacheRef = useRef<Map<string, SessionGraphTraceResponse | null>>(new Map());

  // Collaboration share dialog + toast
  const [sharePayload, setSharePayload] = useState<ShareMemoryPayload | null>(null);
  const [sendToast, setSendToast] = useState<SendToastState | null>(null);

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const inspectorScrollRef = useRef<HTMLDivElement | null>(null);
  const mounted = useRef(false);
  const scrollFrame = useRef<number | null>(null);
  const cancelScroll = useCallback(() => {
    if (scrollFrame.current != null) window.cancelAnimationFrame(scrollFrame.current);
    scrollFrame.current = null;
  }, []);
  const copyTimerRef = useRef<number | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const metaGenRef = useRef(0);
  const indexGenRef = useRef(0);
  const inspectorGenRef = useRef(0);
  const filesGenRef = useRef(0);
  const traceGenRef = useRef(0);
  const errorsGenRef = useRef(0);
  const feedRequestGenRef = useRef(0);
  const selectedRef = useRef<SelectedTarget | null>(null);
  const memoryRef = useRef<HTMLDivElement>(null);
  const workbenchRef = useRef<HTMLDivElement | null>(null);
  const returnRowRef = useRef<string | null>(null);
  const focusTargetRef = useRef<string | null>(null);
  selectedRef.current = selected;

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      ++inspectorGenRef.current;
      ++filesGenRef.current;
      ++traceGenRef.current;
      cancelScroll();
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      if (toastTimerRef.current !== null) window.clearTimeout(toastTimerRef.current);
    };
  }, [cancelScroll]);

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
    if (!mounted.current) return;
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
    async (node: string, schemaVersion?: number, retry?: SessionGraphRemoteError) => {
      const gen = ++errorsGenRef.current;
      if (!online || schemaVersion == null || schemaVersion < 6) {
        setRecentErrors([]);
        setRecentErrorsLoading(false);
        return;
      }
      setRecentErrorsLoading(true);
      setDashboardError(null);
      try {
        const res = await api.querySessionGraph<SessionGraphRecallResponse>({
          operation: "recall", query: errorsQuery, has_errors: true,
          node: retry?.hubId ?? node, limit: 5,
        });
        if (errorsGenRef.current !== gen) return;
        if (!Array.isArray(res.cards) || !res.cards.every(card => isItem(card, "recall")) || !validDiagnostics(res)) throw new Error("Invalid recent errors response");
        const cards = appendRows([], res.cards, retry?.hubId);
        setRecentErrors(prev => retry ? appendRows(prev, cards) : cards);
        setDashboardWarnings(prev => mergeWarnings(retry ? prev : undefined, res, retry?.hubId));
      } catch (err) {
        if (errorsGenRef.current === gen) setDashboardError(errorText(err));
      } finally {
        if (errorsGenRef.current === gen) setRecentErrorsLoading(false);
      }
    },
    [online]
  );

  const invalidateIndex = useCallback(() => {
    ++metaGenRef.current;
    ++errorsGenRef.current;
    setRecentErrors([]);
    setRecentErrorsLoading(false);
    setDashboardError(null);
    setDashboardWarnings(undefined);
    setWorkspaces([]);
    setWorkspaceError(null);
    setWorkspaceWarnings(undefined);
    setRetryingMeta(false);
    setMetaRetryError(null);
  }, []);

  const loadMeta = useCallback(
    async (node: string) => {
      invalidateIndex();
      const gen = metaGenRef.current;
      setStatus(null);
      setMetaError(null);
      if (!online) return;
      try {
        const st = await api.sessionGraphStatus(node);
        if (metaGenRef.current !== gen) return;
        if (typeof st?.indexed !== "boolean" || !validDiagnostics(st) || !validSourceStats(st.bySource)) throw new Error("Invalid index status");
        setStatus(st);
        if (!st.indexed) {
          invalidateIndex();
          return;
        }
        void loadRecentErrors(node, st.schemaVersion);
      } catch (err) {
        if (metaGenRef.current === gen) setMetaError(errorText(err));
        return;
      }
      try {
        const ws = await api.querySessionGraph<SessionGraphWorkspacesResponse>({
          operation: "workspaces", limit: 50, node,
        });
        if (metaGenRef.current !== gen) return;
        if (!validWorkspaces(ws.workspaces) || !validDiagnostics(ws)) throw new Error("Invalid workspaces response");
        setWorkspaces(ws.workspaces);
        setWorkspaceWarnings(ws);
      } catch (err) {
        if (metaGenRef.current === gen) setWorkspaceError(errorText(err));
      }
    },
    [invalidateIndex, loadRecentErrors, online]
  );

  // React can batch start and completion of a fast index run. The completed
  // run ID still changes when the syncing flag stays false across renders.
  useEffect(() => {
    void loadMeta(nodeFilter);
    return () => {
      ++metaGenRef.current;
      ++errorsGenRef.current;
      ++indexGenRef.current;
    };
  }, [loadMeta, nodeFilter, syncing, completedSyncId]);

  const retryMetaNode = async (hubId: string) => {
    if (!online || retryingMeta) return;
    const gen = metaGenRef.current;
    setRetryingMeta(true);
    setMetaRetryError(null);
    try {
      // Aggregate statistics cannot be reconstructed by adding one node's
      // counters. Refresh only the affected aggregate after the node recovers.
      if (status?.remoteErrors?.some(error => error.hubId === hubId)) {
        const peer = await api.sessionGraphStatus(hubId);
        if (metaGenRef.current !== gen) return;
        const fresh = nodeFilter === hubId ? peer : await api.sessionGraphStatus(nodeFilter);
        if (metaGenRef.current !== gen) return;
        if (typeof fresh?.indexed !== "boolean" || !validDiagnostics(fresh) || !validSourceStats(fresh.bySource)) throw new Error("Invalid index status");
        if (!fresh.indexed) invalidateIndex();
        setStatus(fresh);
        if (!fresh.indexed) return;
      }
      if (workspaceWarnings?.remoteErrors?.some(error => error.hubId === hubId)) {
        const read = (node: string) => api.querySessionGraph<SessionGraphWorkspacesResponse>({
          operation: "workspaces", limit: 50, node,
        });
        const peer = await read(hubId);
        if (metaGenRef.current !== gen) return;
        const fresh = nodeFilter === hubId ? peer : await read(nodeFilter);
        if (metaGenRef.current !== gen) return;
        if (!validWorkspaces(fresh.workspaces) || !validDiagnostics(fresh)) throw new Error("Invalid workspaces response");
        setWorkspaces(fresh.workspaces);
        setWorkspaceWarnings(fresh);
      }
    } catch (err) {
      if (metaGenRef.current === gen) setMetaRetryError(errorText(err));
    } finally {
      if (metaGenRef.current === gen) setRetryingMeta(false);
    }
  };

  const scrollToAnchor = useCallback((smooth = true) => {
    const container = inspectorScrollRef.current;
    if (!container) return;
    const anchorEl = container.querySelector<HTMLElement>(".gm-msg.anchored");
    if (!anchorEl) return;
    anchorEl.scrollIntoView({ behavior: smooth ? "smooth" : "auto", block: "center" });
  }, []);

  // Lazy-load Files sub-tab only when clicked (cached per node+sessionId)
  const ensureSessionFiles = useCallback(async (target: SelectedTarget) => {
    if (!online) return;
    setFilesError(null);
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
      if (!Array.isArray(res.files) || !res.files.every(validFile)) throw new Error("Invalid session files response");
      filesCacheRef.current.set(key, res.files);
      setSessionFiles(res.files);
    } catch (err) {
      if (filesGenRef.current === gen) setFilesError(errorText(err));
    } finally {
      if (filesGenRef.current === gen) setSessionFilesLoading(false);
    }
  }, [online]);

  // Lazy-load Lineage sub-tab only when clicked (cached per node+sessionId)
  const ensureSessionTrace = useCallback(async (target: SelectedTarget) => {
    if (!online) return;
    setTraceError(null);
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
      if (!validTrace(res)) throw new Error("Invalid lineage response");
      traceCacheRef.current.set(key, res);
      setSessionTrace(res);
    } catch (err) {
      if (traceGenRef.current === gen) setTraceError(errorText(err));
    } finally {
      if (traceGenRef.current === gen) setSessionTraceLoading(false);
    }
  }, [online]);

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
      if (!online) return;
      if (!target.node && nodeFilter.toLowerCase() === "all") {
        setErrorMsg("Choose a single node to open this untagged session.");
        return;
      }
      const nextFold = opts?.foldTools ?? inspectorFoldTools;
      const nextTurns = opts?.turns ?? windowTurns;
      const nextBudget = opts?.maxChars ?? budgetChars;
      const prevTarget = selectedRef.current;
      const isNewSession =
        prevTarget?.sessionId !== target.sessionId || prevTarget?.node !== target.node;

      cancelScroll();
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
        setFilesError(null);
        setTraceError(null);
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
                ...(nextBudget > 0 ? { max_chars: nextBudget } : {}),
                node: target.node,
              }
            : {
                operation: "session" as const,
                session_id: target.sessionId,
                start_seq: 0,
                fold_tools: nextFold,
                ...(nextBudget > 0 ? { max_chars: nextBudget } : {}),
                node: target.node,
              };
        // Resolve the initial window by its wire identity. File trails only carry IDs.
        // The inspector displays source/anchor discrepancies read-only. Subsequent
        // pages and events must match the full selection before merging.
        const decoded = decodeInspectorSessionResponse(await api.querySessionGraph(payload), {
          sessionId: target.sessionId, node: target.node,
        });
        if (inspectorGenRef.current !== gen) return;
        if (!decoded.ok) throw new Error(decoded.error);
        if (!target.source) {
          const { source, title, workspace } = decoded.data.session;
          setSelected({ ...target, source, title: title || target.title, workspace });
        }
        if (decoded.data.window.foldTools !== nextFold) throw new Error("Invalid session window");
        setLoadedSettings({ foldTools: nextFold, turns: nextTurns, budget: nextBudget });
        setInspectorData(mergeWindow(decoded.data, payload, null));
        if (target.anchorStartSeq >= 0) {
          scrollFrame.current = window.requestAnimationFrame(() => {
            scrollFrame.current = window.requestAnimationFrame(() => {
              scrollFrame.current = null;
              if (gen === inspectorGenRef.current) scrollToAnchor(false);
            });
          });
        }
      } catch (err) {
        if (inspectorGenRef.current !== gen) return;
        setInspectorError(errorText(err));
      } finally {
        if (inspectorGenRef.current === gen) {
          setInspectorLoading(false);
        }
      }
    },
    [budgetChars, cancelScroll, inspectorFoldTools, nodeFilter, online, scrollToAnchor, windowTurns]
  );

  const handleCloseInspector = useCallback(() => {
    cancelScroll();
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
    returnRowRef.current = focusTargetRef.current;
    focusTargetRef.current = null;
  }, [cancelScroll]);

  useLayoutEffect(() => {
    const workbench = workbenchRef.current;
    if (!workbench || workbench.hidden || sharePayload) return;
    if (selected) {
      // On narrow screens the feed is hidden. Dashboard rows also unmount.
      if (window.innerWidth < 1024 || focusTargetRef.current?.startsWith("dashboard:")) {
        workbench.querySelector<HTMLElement>(".gm-icon-close")?.focus({ preventScroll: true });
      }
    } else if (returnRowRef.current) {
      const rows = workbench.querySelectorAll<HTMLElement>("[data-memory-row]");
      const row = Array.from(rows).find(item => item.dataset.memoryRow === returnRowRef.current);
      (row ?? searchInputRef.current)?.focus();
      returnRowRef.current = null;
    }
  }, [selected?.rowKey]);

  const handleSelectRecallCard = useCallback(
    (card: SessionGraphRecallCard, rowKey: string) => {
      focusTargetRef.current = rowKey;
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
      focusTargetRef.current = rowKey;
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
      focusTargetRef.current = feedKey(sess);
      void fetchInspector({
        rowKey: feedKey(sess),
        sessionId: sess.sessionId,
        source: sess.source,
        title: sess.title || t.sessiongraph.untitledSession,
        workspace: sess.workspace,
        aroundSeq: null,
        anchorStartSeq: -1,
        anchorEndSeq: -1,
        node: resolveTargetNode(sess, nodeFilter),
      });
    },
    [fetchInspector, nodeFilter, t.sessiongraph.untitledSession]
  );

  const handleSelectSessionById = useCallback(
    (sessionId: string, source = "", title = "", workspace = "", node?: string) => {
      void fetchInspector({
        rowKey: `sid:${sessionId}`,
        sessionId,
        source,
        title: title || sessionId.slice(0, 18),
        workspace,
        aroundSeq: null,
        anchorStartSeq: -1,
        anchorEndSeq: -1,
        node: resolveTargetNode({ nodeId: node }, nodeFilter),
      });
    },
    [fetchInspector, nodeFilter]
  );

  const operation = searchMode === "touched" || activeQuery ? searchMode : "timeline";
  const request = useMemo<FeedRequest>(() => {
    const limit = {
      timeline: TIMELINE_PAGE_SIZE, touched: TOUCHED_PAGE_SIZE,
      recall: RECALL_PAGE_SIZE, search: SEARCH_PAGE_SIZE,
    }[operation];
    return {
      operation, limit, node: nodeFilter,
      query: activeQuery || undefined,
      source: sourceFilter.trim() || undefined,
      workspace: workspaceFilter.trim() || undefined,
      since: computeSince(timeRange),
      has_errors: operation === "recall" && errorsOnly ? true : undefined,
      kinds: operation === "search" && roleFilter ? [roleFilter] : undefined,
      dedupe_by_session: operation === "search" ? true : undefined,
    };
  }, [operation, activeQuery, sourceFilter, workspaceFilter, timeRange, nodeFilter, roleFilter, errorsOnly, revision]);

  const resetFeed = useCallback(() => {
    ++feedRequestGenRef.current;
    setFeed(undefined);
    setFeedError(null);
    setContinuationError(null);
    setSearching(false);
    setLoadingMoreResults(false);
  }, []);

  const runSearch = useCallback((term: string, mode: SearchMode, onlyErrors: boolean, record = false) => {
    if (!online) return;
    const clean = term.trim();
    setOverviewOpen(false);
    setVaultOpen(false);
    setErrorMsg(null);
    resetFeed();
    setSearchMode(mode);
    setErrorsOnly(mode === "recall" && onlyErrors);
    setActiveQuery(mode === "recall" && onlyErrors && !clean ? errorsQuery : clean);
    setRevision(value => value + 1);
    if (record && clean) pushRecentSearch(clean);
  }, [online, pushRecentSearch, resetFeed]);

  const loadPage = useCallback(async (
    snapshot: FeedRequest, offset: number, previous?: FeedPage, retry?: SessionGraphRemoteError,
  ) => {
    if (!online) return;
    const gen = ++feedRequestGenRef.current;
    setSearching(!previous);
    setLoadingMoreResults(!!previous);
    setFeedError(null);
    setContinuationError(null);
    try {
      const response = await api.querySessionGraph<FeedResponse>({
        ...snapshot, offset, node: retry?.hubId ?? snapshot.node,
      });
      if (gen !== feedRequestGenRef.current) return;
      if (response.operation !== snapshot.operation) throw new Error("Invalid memory response");
      const page = readFeedPage(response, offset, previous, retry?.hubId);
      setFeed(page);
      if (!previous && window.innerWidth >= 1024) {
        const card = page.cards[0];
        const hit = page.hits[0];
        if (card) handleSelectRecallCard(card, feedKey(card));
        else if (hit) handleSelectHit(hit, feedKey(hit));
      }
    } catch (err) {
      if (gen !== feedRequestGenRef.current) return;
      if (previous) {
        setContinuationError(errorText(err));
      } else {
        setFeed(undefined);
        setFeedError(errorText(err));
      }
    } finally {
      if (gen === feedRequestGenRef.current) {
        setSearching(false);
        setLoadingMoreResults(false);
      }
    }
  }, [online, handleSelectHit, handleSelectRecallCard]);

  // Changing the Inspector's fold or budget settings must not resubmit the feed.
  const loadPageRef = useRef(loadPage);
  loadPageRef.current = loadPage;
  useEffect(() => {
    resetFeed();
    focusTargetRef.current = null;
    handleCloseInspector();
    if (online && status?.indexed) void loadPageRef.current(request, 0);
    return () => { ++feedRequestGenRef.current; };
  }, [request, status?.indexed, online, resetFeed, handleCloseInspector]);

  useEffect(() => {
    setErrorMsg(null);
    setReindexNotice(null);
    setReindexFailures([]);
    filesCacheRef.current.clear();
    traceCacheRef.current.clear();
  }, [online, nodeFilter, syncing, completedSyncId]);

  const handleLoadMoreResults = () => {
    if (!feed || searching || loadingMoreResults) return;
    const offset = feed.retryOffset ?? feed.nextOffset;
    if (offset != null) void loadPage(request, offset, feed);
  };

  const retryFeedNode = (error: SessionGraphRemoteError) => {
    if (feed && !loadingMoreResults) void loadPage(request, 0, feed, error);
  };

  // Keyboard shortcuts: Cmd/Ctrl+K focus, Up/Down navigate cards, Esc close/clear
  useEffect(() => {
    const settings = workbenchRef.current?.closest('[data-slot="settings-center"]');
    const onKeyDown = (e: KeyboardEvent) => {
      if (sharePayload || vaultVisible) return;
      if (settings && (!(e.target instanceof Element) || !memoryRef.current?.contains(e.target))) return;
      const modals = document.querySelectorAll('dialog[open], [aria-modal="true"]');
      if (Array.from(modals).some(modal => modal !== settings)) return;
      const row = e.target instanceof HTMLElement && e.target.hasAttribute("data-memory-row") ? e.target : null;
      if (row && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.repeat &&
          !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) {
        const list = row.closest(".gm-card-list, .gm-err-list");
        const buttons = Array.from(list?.querySelectorAll<HTMLButtonElement>("[data-memory-row]") ?? []);
        const current = buttons.findIndex(button => button === row);
        if (current >= 0) {
          const next = listIndex(e.key, current, buttons.length);
          if (next !== undefined) {
            e.preventDefault();
            const card = row.classList.contains("gm-card-title");
            // The first arrow opens the focused timeline row before cycling.
            const button = card && !selected && e.key.startsWith("Arrow") ? row : buttons[next];
            button.focus();
            if (card) button.click();
            return;
          }
        }
      }
      const action = memoryShortcut(e, settings);
      if (!action) return;
      if (action === "focus") {
        e.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }
      if (action === "escape") {
        if (selected) {
          e.preventDefault();
          handleCloseInspector();
        } else if (online && e.target === searchInputRef.current && query) {
          e.preventDefault();
          setQuery("");
          runSearch("", searchMode, errorsOnly);
        }
        return;
      }
      if (!online || searching || !feed) return;
      const items = [...feed.cards, ...feed.hits, ...feed.sessions];
      if (!items.length) return;
      const index = items.findIndex(item => feedKey(item) === selected?.rowKey);
      const delta = action === "next" ? 1 : -1;
      const item = items[index < 0 ? 0 : (index + delta + items.length) % items.length];
      e.preventDefault();
      if ("chunkIdx" in item) handleSelectRecallCard(item, feedKey(item));
      else if ("seq" in item) handleSelectHit(item, feedKey(item));
      else handleSelectRecent(item);
    };
    // Let local controls consume keys first, then handle Escape before the
    // settings shell's window listener, regardless of effect registration order.
    if (settings) {
      document.addEventListener("keydown", onKeyDown);
      return () => document.removeEventListener("keydown", onKeyDown);
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    errorsOnly, feed, handleCloseInspector, handleSelectHit, handleSelectRecallCard,
    handleSelectRecent, online, query, runSearch, searching, searchMode, selected, sharePayload, vaultVisible,
  ]);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    runSearch(query, searchMode, errorsOnly, true);
  };

  const handleModeChange = (mode: SearchMode) => {
    if (mode !== searchMode) runSearch(query, mode, false);
  };

  const handleTraceFile = (filePath: string) => {
    const keyword = shortBaseName(filePath);
    setQuery(keyword);
    runSearch(keyword, "touched", false, true);
  };

  const handleNodeChange = (node: string) => {
    if (node === nodeFilter || !online) return;
    setOverviewOpen(false);
    invalidateIndex();
    setStatus(null);
    resetFeed();
    setNodeFilter(node);
  };

  const handleResetFilters = () => {
    setSourceFilter("");
    setWorkspaceFilter("");
    setTimeRange("all");
    handleNodeChange("local");
    setRoleFilter("");
    runSearch(query, searchMode, false);
  };

  const handleClearQuery = () => {
    setQuery("");
    runSearch("", searchMode, errorsOnly);
  };

  const handleReindex = async () => {
    if (!online || syncing || rebuilding.current) return;
    rebuilding.current = true;
    setReindexFailures([]);
    const gen = ++indexGenRef.current;
    setReindexing(true);
    setErrorMsg(null);
    setReindexNotice(null);
    try {
      const report = await api.querySessionGraph<SessionGraphIndexResponse>({
        operation: "index",
        node: nodeFilter.trim() || undefined,
      });
      if (indexGenRef.current !== gen) return;
      if (!validIndexReport(report)) throw new Error(syncMessages[resolvedLocale].invalidReport);
      setReindexFailures(report.failed);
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
    } catch (err) {
      if (indexGenRef.current === gen) setErrorMsg(errorText(err));
    } finally {
      rebuilding.current = false;
      if (mounted.current) setReindexing(false);
    }
  };

  // Preserve scroll position when prepending the previous context window.
  const handleLoadEarlierWindow = useCallback(async () => {
    if (
      !online ||
      !selected ||
      !inspectorData ||
      inspectorData.prevSeq == null ||
      inspectorLoading ||
      inspectorLoadingEarlier
    ) {
      return;
    }
    const gen = inspectorGenRef.current;
    const before = earlierBoundary(inspectorData);
    if (before == null) return;
    // Unbounded legacy responses expect the predecessor itself, inclusively.
    const cursor = "boundedEndSeq" in inspectorData.window ? before : inspectorData.prevSeq;
    const container = inspectorScrollRef.current;
    const prevScrollHeight = container?.scrollHeight ?? 0;
    const prevScrollTop = container?.scrollTop ?? 0;

    setInspectorLoadingEarlier(true);
    setInspectorError(null);
    try {
      const response = await api.querySessionGraph({
        operation: "session",
        session_id: selected.sessionId,
        before_seq: cursor,
        fold_tools: inspectorFoldTools,
        ...(budgetChars > 0 ? { max_chars: budgetChars } : {}),
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      const decoded = decodeInspectorSessionResponse(response, selected);
      if (!decoded.ok) throw new Error(decoded.error);
      if (decoded.data.window.foldTools !== inspectorFoldTools) throw new Error("Invalid session window");
      setInspectorData(prev => prev ? mergeWindow(decoded.data, { before_seq: before }, prev) : prev);
      cancelScroll();
      scrollFrame.current = window.requestAnimationFrame(() => {
        scrollFrame.current = null;
        const el = inspectorScrollRef.current;
        if (!el || gen !== inspectorGenRef.current) return;
        const deltaHeight = el.scrollHeight - prevScrollHeight;
        el.scrollTop = prevScrollTop + Math.max(0, deltaHeight);
      });
    } catch (err) {
      if (inspectorGenRef.current !== gen) return;
      setInspectorError(errorText(err));
    } finally {
      if (inspectorGenRef.current === gen) setInspectorLoadingEarlier(false);
    }
  }, [
    online,
    budgetChars,
    inspectorData,
    inspectorFoldTools,
    inspectorLoading,
    inspectorLoadingEarlier,
    cancelScroll,
    selected,
  ]);

  // Preserve the original upper bound when appending to an anchored window.
  const handleLoadMoreWindow = useCallback(async () => {
    if (
      !online ||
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
      const response = await api.querySessionGraph({
        operation: "session",
        session_id: selected.sessionId,
        start_seq: nextSeq,
        end_seq: endSeq,
        fold_tools: inspectorFoldTools,
        ...(budgetChars > 0 ? { max_chars: budgetChars } : {}),
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      const decoded = decodeInspectorSessionResponse(response, selected);
      if (!decoded.ok) throw new Error(decoded.error);
      if (decoded.data.window.foldTools !== inspectorFoldTools) throw new Error("Invalid session window");
      setInspectorData(prev => prev ? mergeWindow(decoded.data, { start_seq: nextSeq, end_seq: endSeq }, prev) : prev);
    } catch (err) {
      if (inspectorGenRef.current !== gen) return;
      setInspectorError(errorText(err));
    } finally {
      if (inspectorGenRef.current === gen) setInspectorLoadingMore(false);
    }
  }, [
    online,
    budgetChars,
    inspectorData,
    inspectorFoldTools,
    inspectorLoading,
    inspectorLoadingMore,
    selected,
  ]);

  const handleToggleRawEvent = useCallback(
    async (entryKey: string, eventSeq: number, forceRetry = false) => {
      if (!online || !selected) return;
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
        const res = await api.querySessionGraph({
          operation: "event",
          session_id: selected.sessionId,
          seq: eventSeq,
          node: selected.node,
        });
        if (inspectorGenRef.current !== gen) return;
        const decoded = decodeInspectorEventResponse(res, selected, eventSeq);
        if (!decoded.ok) throw new Error(decoded.error);
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: { open: true, loading: false, error: null, event: decoded.data.event },
        }));
      } catch (err) {
        if (inspectorGenRef.current !== gen) return;
        setExpandedEvents((prev) => ({
          ...prev,
          [entryKey]: {
            open: true,
            loading: false,
            error: errorText(err),
            event: null,
          },
        }));
      }
    },
    [expandedEvents, online, selected]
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
      (searchMode === "search" && roleFilter) ||
      errorsOnly
  );

  const tabError = inspectorTab === "files" ? filesError : inspectorTab === "lineage" ? traceError : null;
  const metaWarnings = mergeWarnings(status ?? undefined, workspaceWarnings ?? {});
  const warnings = mergeWarnings(metaWarnings, dashboardWarnings ?? {});
  const retryWarning = (error: SessionGraphRemoteError) => {
    const matches = (other: SessionGraphRemoteError) => other.hubId === error.hubId;
    if (metaWarnings.remoteErrors.some(matches)) void retryMetaNode(error.hubId);
    if (dashboardWarnings?.remoteErrors?.some(matches)) {
      void loadRecentErrors(nodeFilter, status?.schemaVersion, error);
    }
  };
  const showTimeline = operation === "timeline" && !!feed;
  // Present continuation failures via the Inspector's existing error slot.
  const inspectorView = inspectorData?.inspectorContinuationError
    ? { ...inspectorData, inspectorContinuationError: undefined } : inspectorData;

  const diagnostic = (message: string | null) => memoryError(message, resolvedLocale) ?? null;
  const workbench = (
    <div ref={memoryRef} className="flex h-full min-h-0 flex-col gap-3 overflow-hidden bg-background p-4 text-foreground flock-glow-bg sm:px-5 sm:py-4">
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
        statusError={!!metaError}
        vaultOpen={vaultVisible}
        onToggleVault={memoryModuleActive ? () => {
          setVaultVisited(true);
          setVaultOpen(open => !open);
        } : undefined}
        searching={searching}
        reindexing={reindexing}
        syncing={syncing}
        reindexFailures={reindexFailures}
        reindexNotice={reindexNotice}
        errorMsg={diagnostic(errorMsg)}
        searchInputRef={searchInputRef}
        onQueryChange={setQuery}
        onClearQuery={handleClearQuery}
        onSubmit={handleSubmit}
        onModeChange={handleModeChange}
        onSourceChange={setSourceFilter}
        onWorkspaceChange={setWorkspaceFilter}
        onTimeRangeChange={setTimeRange}
        onNodeChange={handleNodeChange}
        onRoleChange={setRoleFilter}
        onErrorsOnlyChange={value => runSearch(query, "recall", value)}
        onResetFilters={handleResetFilters}
        onOpenWizard={reindexing ? undefined : onOpenWizard}
        onReindex={() => void handleReindex()}
        onDismissNotice={() => {
          setErrorMsg(null);
          setReindexNotice(null);
          setReindexFailures([]);
        }}
        entryKindLabel={entryKindLabel}
      />

      {!memoryModuleActive && (
        <div
          role="status"
          className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border bg-secondary/40 px-3.5 py-2 text-xs text-muted-foreground"
        >
          <span>{t.modules.gatingMemoryHint}</span>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-7 px-2.5 text-xs"
            onClick={() => openSettings("modules")}
          >
            {t.modules.openModulesSettings}
          </Button>
        </div>
      )}
      {/* Keep the editor mounted within this connection scope; offline aborts Vault requests. */}
      {vaultVisited && (
        <div className="min-h-0 flex-1 overflow-hidden" hidden={!vaultVisible}>
          <MemoryVaultPanel online={online && memoryModuleActive} lang={resolvedLocale === "zh-CN" ? "zh" : "en"}
            embeddingRevision={embeddingRevision}
            localWorkspaces={nodeFilter === "local" ? workspaces.map(ws => ws.workspace) : []}
            fallbackRetrieval={feed?.cards.length ? feed.retrieval : undefined}
            fallbackCards={feed?.cards.length ? feed.cards : recentErrors} />
        </div>
      )}
      {canShowOverview && (
        <Button size="sm" variant="outline" className="self-start lg:hidden"
          aria-expanded={singlePaneOverview} aria-controls={overviewId}
          onClick={() => setOverviewOpen(open => !open)}>
          {singlePaneOverview ? <ArrowLeft aria-hidden="true" /> : <Settings2 aria-hidden="true" />}
          {singlePaneOverview ? (resolvedLocale === "zh-CN" ? "返回记忆列表" : "Back to memories")
            : (resolvedLocale === "zh-CN" ? "概览与模型设置" : "Overview and model settings")}
        </Button>
      )}
      <div
        className={cn(
          "gm-workbench grid min-h-0 flex-1 grid-cols-1 gap-3 overflow-hidden",
          "lg:grid-cols-[minmax(0,1fr)_minmax(380px,46%)]"
        )}
        ref={workbenchRef}
        hidden={vaultVisible}
      >
        <div className={cn("min-h-0 flex flex-col overflow-hidden rounded-xl border border-border bg-card shadow-xs",
          (selected || singlePaneOverview) && "hidden lg:flex")}>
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
          feed={feed}
          errorMsg={diagnostic(metaError ?? feedError)}
          continuationError={diagnostic(continuationError)}
          onRetry={() => metaError ? void loadMeta(nodeFilter) : void loadPage(request, 0)}
          onReindex={nodeFilter === "local" ? handleReindex : undefined}
          indexBusy={reindexing || syncing}
          onRetryNode={retryFeedNode}
          searching={searching}
          loadingMoreResults={loadingMoreResults}
          selected={selected}
          copiedKey={copiedKey}
          onOpenWizard={reindexing ? undefined : onOpenWizard}
          onQuickQuery={(sample, mode) => {
            setQuery(sample);
            runSearch(sample, mode, false, true);
          }}
          onClearHistory={handleClearHistory}
          onSourceChange={setSourceFilter}
          onWorkspaceChange={setWorkspaceFilter}
          onSelectRecent={handleSelectRecent}
          onSelectRecallCard={handleSelectRecallCard}
          onSelectHit={handleSelectHit}
          onSelectSessionById={(sid, node, key) => {
            focusTargetRef.current = key;
            handleSelectSessionById(sid, "", "", "", node);
          }}
          onLoadMoreResults={handleLoadMoreResults}
          onTraceFile={handleTraceFile}
          onCopyText={(k, v) => void copyText(k, v)}
          onShareMemory={setSharePayload}
          sourceLabel={sourceLabel}
          entryKindLabel={entryKindLabel}
          />
        </div>

        <aside
          id={overviewId}
          className={cn(
            "min-h-0 flex-col overflow-hidden rounded-xl border border-border bg-card shadow-xs",
            selected || singlePaneOverview ? "flex" : "hidden lg:flex"
          )}
        >
          {selected && online && (
            <div className="flex flex-col gap-1.5 px-3 pt-2.5">
              <MemoryWarnings
                warnings={warnings}
                busy={retryingMeta || recentErrorsLoading}
                onRetryNode={retryWarning}
              />
            </div>
          )}
          {selected && online && metaRetryError && (
            <div
              className="mx-3 mt-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
              role="alert"
            >
              {diagnostic(metaRetryError)}
            </div>
          )}
          {!selected || !online ? (
            <MemoryDashboard
              online={online}
              onEmbeddingChange={invalidateRanking}
              showModelSettings={memoryModuleActive && nodeFilter === "local"}
              errorMsg={diagnostic(metaError ?? metaRetryError ?? workspaceError ?? dashboardError)}
              warnings={showTimeline ? mergeWarnings(warnings, feed) : warnings}
              busy={retryingMeta || recentErrorsLoading || loadingMoreResults}
              onRetry={() => void loadMeta(nodeFilter)}
              onRetryNode={error => {
                const matches = (other: SessionGraphRemoteError) => other.hubId === error.hubId;
                retryWarning(error);
                if (showTimeline && feed.remoteErrors.some(matches)) retryFeedNode(error);
              }}
              status={status}
              sourceStats={sourceStats}
              totalSourceSessions={totalSourceSessions}
              sourceFilter={sourceFilter}
              recentErrors={recentErrors}
              recentErrorsLoading={recentErrorsLoading}
              onSourceChange={setSourceFilter}
              onSelectErrorCard={card => handleSelectRecallCard(card, `dashboard:${feedKey(card)}`)}
              sourceLabel={sourceLabel}
            />
          ) : (
            <MemoryInspector
              tabError={diagnostic(tabError)}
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
              inspectorError={inspectorError ?? inspectorData?.inspectorContinuationError ?? null}
              settingsMismatch={!!inspectorData && (loadedSettings?.foldTools !== inspectorFoldTools ||
                loadedSettings.turns !== windowTurns || loadedSettings.budget !== budgetChars)}
              inspectorData={inspectorView}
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
        online={online}
        roomsLoading={roomsLoading}
        roomsError={roomsError}
        peersLoading={peersLoading}
        peersError={peersError}
        existingSessions={existingSessions}
        payload={sharePayload}
        rooms={rooms}
        peers={peers}
        onClose={() => setSharePayload(null)}
        onSent={showSendToast}
      />

      {sendToast && (
        <div
          className="fixed right-5 bottom-5 z-50 flex max-w-md items-center gap-2.5 rounded-xl border border-border bg-card px-3.5 py-2.5 text-xs text-foreground shadow-lg"
          role="status"
        >
          <CheckCircle2 size={15} className="shrink-0 text-emerald-600 dark:text-emerald-400" />
          <span className="min-w-0 flex-1 font-medium">
            {fmt(t.sessiongraph.sendToastSent, { target: sendToast.targetLabel })}
          </span>
          {onNavigateToRoom && (
            <Button
              type="button"
              size="sm"
              className="h-7 shrink-0 px-2.5 text-xs"
              onClick={() => {
                const rid = sendToast.roomId;
                setSendToast(null);
                onNavigateToRoom(rid);
              }}
            >
              <span>{t.sessiongraph.sendToastOpenRoom}</span>
              <ArrowRight size={12} />
            </Button>
          )}
          <button
            type="button"
            className="inline-flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            onClick={() => setSendToast(null)}
            aria-label={t.sessiongraph.sendCloseBtn}
          >
            <X size={13} />
          </button>
        </div>
      )}
    </div>
  );

  return (
    <UiTooltipProvider>
      <div className="page-scroll">{workbench}</div>
    </UiTooltipProvider>
  );
};
