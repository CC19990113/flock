import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  Brain,
  Check,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  Crosshair,
  Database,
  FileCode2,
  FileText,
  FolderGit2,
  GitBranch,
  Layers,
  RefreshCw,
  RotateCcw,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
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
  SessionGraphTimelineSession,
  SessionGraphTouchedFile,
  SessionGraphTouchedResponse,
  SessionGraphTraceNode,
  SessionGraphTraceResponse,
  SessionGraphWorkspaceStat,
  SessionGraphWorkspacesResponse,
} from "../types";

type SearchMode = "recall" | "search" | "touched";
type TimeRangeKey = "all" | "24h" | "7d" | "30d";
type InspectorTab = "context" | "files" | "lineage";

const RECENT_SEARCHES_KEY = "flock.globalMemory.recentSearches";
const MAX_RECENT_SEARCHES = 6;
const TIMELINE_PAGE_SIZE = 24;
const TOUCHED_PAGE_SIZE = 30;
const WINDOW_TURN_OPTIONS = [2, 4, 8] as const;
const BUDGET_OPTIONS = [
  { value: 8000, label: "8K" },
  { value: 12000, label: "12K" },
  { value: 24000, label: "24K" },
  { value: 0, label: "0" },
] as const;
const ROLE_KINDS = ["user", "assistant", "tool", "tool_result"] as const;

const TIME_RANGE_MS: Record<TimeRangeKey, number | null> = {
  all: null,
  "24h": 24 * 60 * 60 * 1000,
  "7d": 7 * 24 * 60 * 60 * 1000,
  "30d": 30 * 24 * 60 * 60 * 1000,
};

interface ExpandedEventState {
  open: boolean;
  loading: boolean;
  error: string | null;
  event: SessionGraphRawEvent | null;
}

interface SelectedTarget {
  rowKey: string;
  sessionId: string;
  source: string;
  title: string;
  workspace: string;
  aroundSeq: number | null;
  anchorStartSeq: number;
  anchorEndSeq: number;
  node?: string;
}

interface DigestSegment {
  kind: "intent" | "answer" | "error" | "files" | "plain";
  text: string;
}

const ENTRY_KIND_TONE: Record<string, string> = {
  user: "blue",
  assistant: "green",
  tool: "amber",
  tool_result: "purple",
  title: "slate",
  session_link: "teal",
};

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

const SOURCE_COLOR_VAR: Record<string, string> = {
  dsh: "var(--accent)",
  antigravity: "var(--green)",
  chatgpt: "var(--blue)",
  codex: "var(--blue)",
  claude: "var(--amber)",
  claude_code: "var(--amber)",
  grok: "var(--teal)",
  grok_build: "var(--teal)",
  cursor: "var(--teal)",
  codebuddy: "var(--teal)",
  codebuddy_cn: "var(--teal)",
  zcode: "var(--purple)",
  qoder: "var(--green)",
  qodercli: "var(--green)",
  kimi: "var(--blue)",
  kimi_code: "var(--blue)",
  flock_rooms: "var(--text-muted)",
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

function shortBaseName(path: string): string {
  const cleaned = path.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  if (!cleaned) return path;
  const parts = cleaned.split("/");
  return parts[parts.length - 1] || cleaned;
}

function loadRecentSearches(): string[] {
  try {
    const raw = window.localStorage.getItem(RECENT_SEARCHES_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((x): x is string => typeof x === "string" && x.trim().length > 0)
      .slice(0, MAX_RECENT_SEARCHES);
  } catch {
    return [];
  }
}

function saveRecentSearches(items: string[]): void {
  try {
    window.localStorage.setItem(RECENT_SEARCHES_KEY, JSON.stringify(items));
  } catch {
    // ignore storage errors
  }
}

function resolveTargetNode(
  item: { nodeId?: string; peerPrefix?: string },
  nodeFilter: string
): string | undefined {
  if (item.nodeId && item.nodeId.trim()) return item.nodeId.trim();
  if (item.peerPrefix && item.peerPrefix.trim()) return item.peerPrefix.trim();
  const trimmed = nodeFilter.trim();
  if (trimmed && trimmed !== "all" && trimmed !== "local") return trimmed;
  return undefined;
}

function formatRawEventPayload(ev: SessionGraphRawEvent): string {
  const payload =
    ev.data !== undefined ? ev.data : ev.record !== undefined ? ev.record : ev;
  if (typeof payload === "string") return payload;
  try {
    return JSON.stringify(payload, null, 2);
  } catch {
    return String(payload);
  }
}

function parseDigestSegments(digest: string): DigestSegment[] {
  const raw = (digest || "").trim();
  if (!raw) return [];
  const parts = raw
    .split(/\s+\|\s+/)
    .map((p) => p.trim())
    .filter(Boolean);
  const segments: DigestSegment[] = [];
  for (const part of parts) {
    if (/^Q:\s*/i.test(part)) {
      segments.push({ kind: "intent", text: part.replace(/^Q:\s*/i, "") });
    } else if (/^A:\s*/i.test(part)) {
      segments.push({ kind: "answer", text: part.replace(/^A:\s*/i, "") });
    } else if (/^E:\s*/i.test(part)) {
      segments.push({ kind: "error", text: part.replace(/^E:\s*/i, "") });
    } else if (/^F:\s*/i.test(part)) {
      segments.push({ kind: "files", text: part.replace(/^F:\s*/i, "") });
    } else {
      segments.push({ kind: "plain", text: part });
    }
  }
  return segments;
}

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

function computeSince(range: TimeRangeKey): number | undefined {
  const delta = TIME_RANGE_MS[range];
  return delta === null ? undefined : Date.now() - delta;
}

function countTraceDescendants(nodes: SessionGraphTraceNode[] | undefined): number {
  if (!nodes || nodes.length === 0) return 0;
  let total = 0;
  for (const n of nodes) {
    total += 1 + countTraceDescendants(n.descendants);
  }
  return total;
}

function buildContextMarkdown(
  target: SelectedTarget,
  data: SessionGraphSessionResponse
): string {
  const lines: string[] = [
    `# ${target.title}`,
    `- source: \`${target.source}\``,
    `- session_id: \`${target.sessionId}\``,
  ];
  if (target.workspace) lines.push(`- workspace: \`${target.workspace}\``);
  lines.push(
    `- window: \`seq ${data.window.startSeq ?? 0}..${data.window.endSeq ?? 0}\` (${data.usedChars} chars)`
  );
  lines.push("");
  for (const entry of data.entries) {
    const turnTag = typeof entry.turn === "number" ? ` T${entry.turn}` : "";
    lines.push(`### ${entry.kind} (#${entry.seq}${turnTag})`);
    if (entry.folded) {
      lines.push(`> ${entry.text}`);
    } else {
      lines.push(entry.text);
    }
    lines.push("");
  }
  return lines.join("\n").trim();
}

interface SessionGraphViewProps {
  online: boolean;
  syncing?: boolean;
  onOpenWizard?: () => void;
  remoteHubs?: RemoteHubSummary[];
}

export const SessionGraphView: React.FC<SessionGraphViewProps> = ({
  online,
  syncing,
  onOpenWizard,
  remoteHubs = [],
}) => {
  const { t, resolvedLocale } = usePreferences();

  const [query, setQuery] = useState("");
  const [activeQuery, setActiveQuery] = useState("");
  const [searchMode, setSearchMode] = useState<SearchMode>("recall");
  const [sourceFilter, setSourceFilter] = useState<string>("");
  const [workspaceFilter, setWorkspaceFilter] = useState<string>("");
  const [timeRange, setTimeRange] = useState<TimeRangeKey>("all");
  const [nodeFilter, setNodeFilter] = useState<string>("local");
  const [roleFilter, setRoleFilter] = useState<string>("");
  const [recentSearches, setRecentSearches] = useState<string[]>(() => loadRecentSearches());

  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [workspaces, setWorkspaces] = useState<SessionGraphWorkspaceStat[]>([]);
  const [recentSessions, setRecentSessions] = useState<SessionGraphTimelineSession[]>([]);
  const [recentTruncated, setRecentTruncated] = useState(false);
  const [loadingRecent, setLoadingRecent] = useState(false);
  const [loadingMoreRecent, setLoadingMoreRecent] = useState(false);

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
  const [inspectorError, setInspectorError] = useState<string | null>(null);
  const [inspectorData, setInspectorData] = useState<SessionGraphSessionResponse | null>(null);
  const [expandedEvents, setExpandedEvents] = useState<Record<string, ExpandedEventState>>({});

  // Inspector sub-tabs data
  const [sessionFiles, setSessionFiles] = useState<SessionGraphTouchedFile[] | null>(null);
  const [sessionFilesLoading, setSessionFilesLoading] = useState(false);
  const [sessionTrace, setSessionTrace] = useState<SessionGraphTraceResponse | null>(null);
  const [sessionTraceLoading, setSessionTraceLoading] = useState(false);

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const inspectorScrollRef = useRef<HTMLDivElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const feedGenRef = useRef(0);
  const timelineGenRef = useRef(0);
  const inspectorGenRef = useRef(0);
  const subTabGenRef = useRef(0);
  const selectedRef = useRef<SelectedTarget | null>(null);
  selectedRef.current = selected;

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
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

  const handleClearHistory = () => {
    setRecentSearches([]);
    saveRecentSearches([]);
  };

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
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedKey(null);
        copyTimerRef.current = null;
      }, 1800);
    }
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
      } else {
        setWorkspaces([]);
      }
    } catch {
      // Graceful fallback
    }
  }, [online]);

  useEffect(() => {
    void loadMeta();
  }, [loadMeta, syncing]);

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
      if (append) {
        setLoadingMoreRecent(true);
      } else {
        setLoadingRecent(true);
      }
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
        setRecentSessions((prev) => (append ? [...prev, ...list] : list));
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
    if (!activeQuery && searchMode !== "touched" && status?.indexed && online) {
      void loadRecentTimeline(sourceFilter, workspaceFilter, timeRange, nodeFilter, 0, false);
    }
  }, [
    activeQuery,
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

  const loadInspectorExtras = useCallback(
    async (sessionId: string, node?: string) => {
      const gen = ++subTabGenRef.current;
      setSessionFiles(null);
      setSessionTrace(null);
      setSessionFilesLoading(true);
      setSessionTraceLoading(true);

      const filesPromise = api
        .querySessionGraph<SessionGraphTouchedResponse>({
          operation: "touched",
          session_id: sessionId,
          limit: 60,
          node,
        })
        .then((res) => {
          if (subTabGenRef.current !== gen) return;
          setSessionFiles(Array.isArray(res?.files) ? res.files : []);
        })
        .catch(() => {
          if (subTabGenRef.current !== gen) return;
          setSessionFiles([]);
        })
        .finally(() => {
          if (subTabGenRef.current === gen) setSessionFilesLoading(false);
        });

      const tracePromise = api
        .querySessionGraph<SessionGraphTraceResponse>({
          operation: "trace",
          session_id: sessionId,
          depth: 3,
          node,
        })
        .then((res) => {
          if (subTabGenRef.current !== gen) return;
          setSessionTrace(res);
        })
        .catch(() => {
          if (subTabGenRef.current !== gen) return;
          setSessionTrace(null);
        })
        .finally(() => {
          if (subTabGenRef.current === gen) setSessionTraceLoading(false);
        });

      await Promise.all([filesPromise, tracePromise]);
    },
    []
  );

  const fetchInspector = useCallback(
    async (
      target: SelectedTarget,
      opts?: { foldTools?: boolean; turns?: number; maxChars?: number; resetTab?: boolean }
    ) => {
      const nextFold = opts?.foldTools ?? inspectorFoldTools;
      const nextTurns = opts?.turns ?? windowTurns;
      const nextBudget = opts?.maxChars ?? budgetChars;
      const isNewSession = selectedRef.current?.sessionId !== target.sessionId;

      const gen = ++inspectorGenRef.current;
      setSelected(target);
      setInspectorFoldTools(nextFold);
      setWindowTurns(nextTurns);
      setBudgetChars(nextBudget);
      if (opts?.resetTab || isNewSession) {
        setInspectorTab("context");
      }
      setInspectorLoading(true);
      setInspectorLoadingMore(false);
      setInspectorError(null);
      setExpandedEvents({});
      if (isNewSession) {
        setInspectorData(null);
        void loadInspectorExtras(target.sessionId, target.node);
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
    [budgetChars, inspectorFoldTools, loadInspectorExtras, scrollToAnchor, windowTurns]
  );

  const handleCloseInspector = useCallback(() => {
    inspectorGenRef.current += 1;
    subTabGenRef.current += 1;
    setSelected(null);
    setInspectorData(null);
    setInspectorError(null);
    setInspectorLoading(false);
    setInspectorLoadingMore(false);
    setExpandedEvents({});
    setSessionFiles(null);
    setSessionTrace(null);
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
      recordHistory?: boolean;
    }) => {
      const nextQ = (opts?.query ?? query).trim();
      const nextMode = opts?.mode ?? searchMode;
      const nextSource = (opts?.source ?? sourceFilter).trim();
      const nextWorkspace = (opts?.workspace ?? workspaceFilter).trim();
      const nextRange = opts?.range ?? timeRange;
      const nextNode = (opts?.node ?? nodeFilter).trim();
      const nextRole = (opts?.role ?? roleFilter).trim();

      if (nextMode === "touched") {
        const gen = ++feedGenRef.current;
        setSearching(true);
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

      if (!nextQ) {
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
        void loadRecentTimeline(nextSource, nextWorkspace, nextRange, nextNode, 0, false);
        return;
      }

      const gen = ++feedGenRef.current;
      setSearching(true);
      setErrorMsg(null);
      setActiveQuery(nextQ);
      if (opts?.recordHistory !== false) {
        pushRecentSearch(nextQ);
      }

      try {
        if (nextMode === "recall") {
          const res = await api.querySessionGraph<SessionGraphRecallResponse>({
            operation: "recall",
            query: nextQ,
            source: nextSource || undefined,
            workspace: nextWorkspace || undefined,
            since: computeSince(nextRange),
            node: nextNode || undefined,
            limit: 20,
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
            limit: 40,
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

  // Keyboard shortcuts: Cmd/Ctrl+K focus, Up/Down navigate cards, Esc close/clear
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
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
    } else {
      setTouchedFiles(null);
      setActiveQuery("");
      setRecallCards(null);
      setHits(null);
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
    if (activeQuery || searchMode === "touched") {
      void runSearch({ source: nextSource, recordHistory: false });
    }
  };

  const handleWorkspaceChange = (nextWs: string) => {
    setWorkspaceFilter(nextWs);
    if (activeQuery || searchMode === "touched") {
      void runSearch({ workspace: nextWs, recordHistory: false });
    }
  };

  const handleTimeRangeChange = (nextRange: TimeRangeKey) => {
    if (nextRange === timeRange) return;
    setTimeRange(nextRange);
    if (activeQuery || searchMode === "touched") {
      void runSearch({ range: nextRange, recordHistory: false });
    }
  };

  const handleNodeChange = (nextNode: string) => {
    setNodeFilter(nextNode);
    if (activeQuery || searchMode === "touched") {
      void runSearch({ node: nextNode, recordHistory: false });
    }
  };

  const handleRoleChange = (nextRole: string) => {
    setRoleFilter(nextRole);
    if (activeQuery && searchMode === "search") {
      void runSearch({ role: nextRole, mode: "search", recordHistory: false });
    }
  };

  const handleResetFilters = () => {
    setSourceFilter("");
    setWorkspaceFilter("");
    setTimeRange("all");
    setNodeFilter("local");
    setRoleFilter("");
    if (activeQuery || searchMode === "touched") {
      void runSearch({
        source: "",
        workspace: "",
        range: "all",
        node: "local",
        role: "",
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
      if (activeQuery || searchMode === "touched") {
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
    const endSeq = inspectorData.window?.endSeq ?? undefined;
    setInspectorLoadingMore(true);
    setInspectorError(null);
    try {
      const more = await api.querySessionGraph<SessionGraphSessionResponse>({
        operation: "session",
        session_id: selected.sessionId,
        start_seq: nextSeq,
        end_seq: endSeq,
        fold_tools: inspectorFoldTools,
        max_chars: budgetChars || 12000,
        node: selected.node,
      });
      if (inspectorGenRef.current !== gen) return;
      setInspectorData((prev) => {
        if (!prev) return more;
        const moreEntries = Array.isArray(more.entries) ? more.entries : [];
        const stuckSameNextSeq = moreEntries.length === 0 && more.nextSeq === nextSeq;
        const mergedEntries = [...prev.entries, ...moreEntries];
        const lastSeq =
          mergedEntries.length > 0
            ? mergedEntries[mergedEntries.length - 1].seq
            : prev.window.endSeq;
        return {
          ...more,
          entries: mergedEntries,
          truncated: stuckSameNextSeq ? false : Boolean(more.truncated),
          nextSeq: stuckSameNextSeq ? null : more.nextSeq,
          usedChars: prev.usedChars + (more.usedChars ?? 0),
          budgetChars: prev.budgetChars + (more.budgetChars ?? 0),
          window: {
            ...prev.window,
            endSeq: more.window?.endSeq ?? lastSeq ?? prev.window.endSeq,
          },
        };
      });
    } catch (err) {
      if (inspectorGenRef.current !== gen) return;
      setInspectorError(err instanceof Error ? err.message : String(err));
    } finally {
      if (inspectorGenRef.current === gen) setInspectorLoadingMore(false);
    }
  }, [budgetChars, inspectorData, inspectorFoldTools, inspectorLoading, inspectorLoadingMore, selected]);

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

  const sourceStats = useMemo(() => {
    if (status?.bySource && status.bySource.length > 0) {
      return status.bySource;
    }
    return [];
  }, [status?.bySource]);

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
      roleFilter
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

  const timeRanges: { key: TimeRangeKey; label: string }[] = [
    { key: "all", label: t.sessiongraph.timeRangeAll },
    { key: "24h", label: t.sessiongraph.timeRange24h },
    { key: "7d", label: t.sessiongraph.timeRange7d },
    { key: "30d", label: t.sessiongraph.timeRange30d },
  ];

  const isTouchedMode = searchMode === "touched";
  const isQueryMode = activeQuery.length > 0 || isTouchedMode;

  const renderTraceNodes = (nodes: SessionGraphTraceNode[], depth = 0): React.ReactNode =>
    nodes.map((node) => {
      const s = node.session;
      return (
        <div key={s.sessionId} className="gm-lineage-branch" style={{ marginLeft: depth * 14 }}>
          <button
            type="button"
            className="gm-lineage-card"
            onClick={() =>
              handleSelectSessionById(
                s.sessionId,
                s.source,
                s.title || t.sessiongraph.untitledSession,
                s.workspace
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
              <span>· {fmt(t.sessiongraph.recentSessionMeta, { turns: s.turns, entries: s.entries })}</span>
            </div>
          </button>
          {node.descendants?.length > 0 && renderTraceNodes(node.descendants, depth + 1)}
        </div>
      );
    });

  return (
    <div className={`gm-shell ${selected ? "has-selection" : ""}`}>
      {/* Top Command Deck */}
      <header className="gm-command-deck">
        <form className="gm-search-row" onSubmit={handleSubmit}>
          <div className="gm-search-box">
            <Search size={15} className="gm-search-icon" />
            <input
              ref={searchInputRef}
              type="text"
              className="gm-search-input"
              placeholder={
                isTouchedMode
                  ? t.sessiongraph.touchedSearchPlaceholder
                  : t.sessiongraph.searchPlaceholder
              }
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            {query ? (
              <button
                type="button"
                className="gm-search-clear"
                onClick={handleClearQuery}
                aria-label="Clear query"
              >
                <X size={13} />
              </button>
            ) : (
              <kbd className="gm-kbd mono">{t.sessiongraph.searchShortcutHint}</kbd>
            )}
          </div>

          <div className="gm-mode-seg" role="group" aria-label={t.sessiongraph.modeLabel}>
            <button
              type="button"
              className={`gm-mode-btn ${searchMode === "recall" ? "active" : ""}`}
              aria-pressed={searchMode === "recall"}
              title={t.sessiongraph.modeRecallHint}
              onClick={() => handleModeChange("recall")}
            >
              <Layers size={13} />
              <span>{t.sessiongraph.recallModeShort}</span>
            </button>
            <button
              type="button"
              className={`gm-mode-btn ${searchMode === "search" ? "active" : ""}`}
              aria-pressed={searchMode === "search"}
              title={t.sessiongraph.modeSearchHint}
              onClick={() => handleModeChange("search")}
            >
              <FileText size={13} />
              <span>{t.sessiongraph.searchModeShort}</span>
            </button>
            <button
              type="button"
              className={`gm-mode-btn ${searchMode === "touched" ? "active" : ""}`}
              aria-pressed={searchMode === "touched"}
              title={t.sessiongraph.modeTouchedHint}
              onClick={() => handleModeChange("touched")}
            >
              <FileCode2 size={13} />
              <span>{t.sessiongraph.modeTouched}</span>
            </button>
          </div>

          <button
            type="submit"
            className="btn btn-primary gm-submit-btn"
            disabled={!online || searching}
          >
            {searching ? <RefreshCw size={14} className="spin" /> : <Sparkles size={14} />}
            <span>{searching ? t.sessiongraph.searching : t.sessiongraph.searchBtn}</span>
          </button>

          <div className="gm-deck-actions">
            {onOpenWizard && (
              <button
                type="button"
                className="btn btn-sm"
                disabled={!online}
                onClick={onOpenWizard}
                title={t.sessiongraph.setupSourcesBtn}
              >
                <SlidersHorizontal size={13} />
                <span className="gm-hide-narrow">{t.sessiongraph.setupSourcesBtn}</span>
              </button>
            )}
            <button
              type="button"
              className="btn btn-sm"
              disabled={!online || reindexing}
              onClick={() => void handleReindex()}
              title={t.sessiongraph.reindexBtn}
            >
              <RefreshCw size={13} className={reindexing ? "spin" : ""} />
              <span className="gm-hide-narrow">
                {reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
              </span>
            </button>
          </div>
        </form>

        <div className="gm-filter-strip">
          <div className="gm-filters-left">
            <SelectDropdown
              value={sourceFilter}
              options={sourceOptions}
              onChange={handleSourceChange}
              ariaLabel={t.sessiongraph.sourceLabel}
              minWidth={128}
            />

            {workspaces.length > 0 && (
              <SelectDropdown
                value={workspaceFilter}
                options={workspaceOptions}
                onChange={handleWorkspaceChange}
                ariaLabel={t.sessiongraph.workspaceLabel}
                minWidth={150}
              />
            )}

            <div className="gm-time-pills" role="group" aria-label={t.sessiongraph.timeRangeLabel}>
              {timeRanges.map((item) => (
                <button
                  key={item.key}
                  type="button"
                  className={`gm-time-pill ${timeRange === item.key ? "active" : ""}`}
                  onClick={() => handleTimeRangeChange(item.key)}
                >
                  {item.label}
                </button>
              ))}
            </div>

            {searchMode === "search" && (
              <div className="gm-time-pills" role="group" aria-label={t.sessiongraph.roleFilterLabel}>
                <button
                  type="button"
                  className={`gm-time-pill ${roleFilter === "" ? "active" : ""}`}
                  onClick={() => handleRoleChange("")}
                >
                  {t.sessiongraph.roleAll}
                </button>
                {ROLE_KINDS.map((kind) => (
                  <button
                    key={kind}
                    type="button"
                    className={`gm-time-pill ${roleFilter === kind ? "active" : ""}`}
                    onClick={() => handleRoleChange(kind)}
                  >
                    {entryKindLabel(kind)}
                  </button>
                ))}
              </div>
            )}

            {remoteHubs.length > 0 && (
              <SelectDropdown
                value={nodeFilter}
                options={nodeOptions}
                onChange={handleNodeChange}
                ariaLabel={t.sessiongraph.nodeLabel}
                minWidth={142}
              />
            )}

            {hasActiveFilters && (
              <button type="button" className="gm-reset-btn" onClick={handleResetFilters}>
                <RotateCcw size={11} />
                <span>{t.sessiongraph.clearFiltersBtn}</span>
              </button>
            )}
          </div>

          <div className="gm-telemetry">
            <Database size={12} style={{ flexShrink: 0 }} />
            {status?.indexed ? (
              <>
                <span className="gm-telemetry-text mono">
                  {fmt(t.sessiongraph.statsIndexed, {
                    sessions: status.sessions,
                    entries: status.entries,
                    workspaces: status.workspaces,
                    size: formatBytes(status.bytes),
                  })}
                </span>
                {typeof status.digests === "number" && (
                  <span className="gm-digest-chip mono">
                    {resolvedLocale === "zh-CN"
                      ? `${status.digests} 卡`
                      : `${status.digests} cards`}
                  </span>
                )}
                <span className="gm-engine-pill mono">{t.sessiongraph.engineBadge}</span>
              </>
            ) : (
              <span className="gm-telemetry-text">{t.sessiongraph.statsNotIndexed}</span>
            )}
          </div>
        </div>

        {(reindexNotice || errorMsg) && (
          <div className={`gm-notice-bar ${errorMsg ? "error" : "ok"}`}>
            <span>{errorMsg || reindexNotice}</span>
            <button
              type="button"
              className="gm-notice-close"
              onClick={() => {
                setErrorMsg(null);
                setReindexNotice(null);
              }}
            >
              <X size={12} />
            </button>
          </div>
        )}
      </header>

      {/* Split-Pane Memory Workbench */}
      <div className="gm-workbench">
        {/* Left Feed Pane */}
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
                        onClick={() => {
                          setQuery(sample);
                          void runSearch({ query: sample, mode: "recall", recordHistory: true });
                        }}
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
                          onClick={() => {
                            setQuery(term);
                            void runSearch({ query: term, mode: searchMode, recordHistory: true });
                          }}
                        >
                          {term}
                        </button>
                      ))}
                      <button
                        type="button"
                        className="gm-history-clear"
                        onClick={handleClearHistory}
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
                    onClick={() => handleSourceChange("")}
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
                        onClick={() => handleSourceChange(active ? "" : st.source)}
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
                          onClick={() => handleWorkspaceChange(active ? "" : ws.workspace)}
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
                        const rowKey = `recent:${sess.source}:${sess.sessionId}`;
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
                            onClick={() => handleSelectRecent(sess)}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                handleSelectRecent(sess);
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
                              <button
                                type="button"
                                className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
                                title={t.sessiongraph.copySessionTooltip}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void copyText(rowKey, sess.sessionId);
                                }}
                              >
                                {isCopied ? <Check size={11} /> : <Copy size={11} />}
                                <span>{sess.sessionId.slice(0, 12)}</span>
                              </button>
                            </div>
                          </article>
                        );
                      })}
                    </div>
                    {recentTruncated && (
                      <div className="gm-feed-footer">
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={!online || loadingMoreRecent}
                          onClick={() =>
                            void loadRecentTimeline(
                              sourceFilter,
                              workspaceFilter,
                              timeRange,
                              nodeFilter,
                              recentSessions.length,
                              true
                            )
                          }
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
                      count: touchedFiles?.length ?? 0,
                      total: totalHits,
                    })}
                  </span>
                  <span className="gm-meta-chip">{t.sessiongraph.touchedFilterTip}</span>
                </div>
                {truncated && <span className="pill slate">{t.sessiongraph.truncatedNote}</span>}
              </div>

              {!touchedFiles || touchedFiles.length === 0 ? (
                <div className="gm-empty-inline">{t.sessiongraph.touchedEmpty}</div>
              ) : (
                <div className="gm-card-list">
                  {touchedFiles.map((file) => (
                    <article
                      key={file.path}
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
                      <div className="gm-trail-row">
                        {file.tools.length > 0 && (
                          <div className="gm-files-row">
                            {file.tools.map((tool) => (
                              <span key={tool} className="gm-tool-chip mono">
                                {tool}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                      <div className="gm-trail-sessions">
                        <span className="gm-digest-tag">{t.sessiongraph.touchedSessionsLabel}</span>
                        {file.sessionIds.slice(0, 6).map((sid) => (
                          <button
                            key={sid}
                            type="button"
                            className="gm-id-btn mono"
                            onClick={() => handleSelectSessionById(sid)}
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
                  <span className="gm-hybrid-badge mono">
                    {t.sessiongraph.searchModeRecallBadge}
                  </span>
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
                <div className="gm-card-list">
                  {recallCards.map((card, index) => {
                    const rowKey = `recall:${card.source}:${card.sessionId}:${card.chunkIdx}:${card.startSeq}:${index}`;
                    const isSelected = selected?.rowKey === rowKey;
                    const tone = SOURCE_TONE[card.source] ?? "slate";
                    const accentColor = SOURCE_COLOR_VAR[card.source] ?? "var(--text-muted)";
                    const isCopied = copiedKey === rowKey;
                    const files = (Array.isArray(card.files) ? card.files : []).filter(
                      (fp) => {
                        const norm = fp.trim().toLowerCase();
                        return norm.length > 0 && norm !== "null" && norm !== "undefined";
                      }
                    );
                    const visibleFiles = files.slice(0, 4);
                    const extraFiles = Math.max(0, files.length - 4);
                    const segments = parseDigestSegments(card.digest).filter(
                      (seg) => !(seg.kind === "files" && files.length > 0)
                    );
                    const bm25Rank = card.matchSignals?.bm25Rank;
                    const vecScore = card.matchSignals?.vecScore;

                    return (
                      <article
                        key={rowKey}
                        role="button"
                        tabIndex={0}
                        className={`gm-card gm-recall-card ${isSelected ? "selected" : ""}`}
                        style={{ "--gm-src-color": accentColor } as React.CSSProperties}
                        onClick={() => handleSelectRecallCard(card, rowKey)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            handleSelectRecallCard(card, rowKey);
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
                                  handleTraceFile(filePath);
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
                            {bm25Rank != null && (
                              <span className="gm-sig-chip bm25 mono">
                                {`${t.sessiongraph.signalBm25} #${bm25Rank}`}
                              </span>
                            )}
                            {vecScore != null && (
                              <span className="gm-sig-chip vec mono">
                                {`${t.sessiongraph.signalVec} ${vecScore.toFixed(2)}`}
                              </span>
                            )}
                            {card.workspace && (
                              <span className="gm-ws-tag mono" title={card.workspace}>
                                <FolderGit2 size={11} />
                                <span>{shortBaseName(card.workspace)}</span>
                              </span>
                            )}
                          </div>
                          <button
                            type="button"
                            className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
                            title={t.sessiongraph.copySessionTooltip}
                            onClick={(e) => {
                              e.stopPropagation();
                              void copyText(rowKey, card.sessionId);
                            }}
                          >
                            {isCopied ? <Check size={11} /> : <Copy size={11} />}
                            <span>{card.sessionId.slice(0, 12)}</span>
                          </button>
                        </div>
                      </article>
                    );
                  })}
                </div>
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
                <div className="gm-card-list">
                  {hits.map((hit, index) => {
                    const rowKey = `hit:${hit.source}:${hit.sessionId}:${hit.seq}:${index}`;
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
                        onClick={() => handleSelectHit(hit, rowKey)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            handleSelectHit(hit, rowKey);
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
                          {renderHighlightedSnippet(hit.snippet)}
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
                          <button
                            type="button"
                            className={`gm-id-btn mono ${isCopied ? "copied" : ""}`}
                            title={t.sessiongraph.copySessionTooltip}
                            onClick={(e) => {
                              e.stopPropagation();
                              void copyText(rowKey, hit.sessionId);
                            }}
                          >
                            {isCopied ? <Check size={11} /> : <Copy size={11} />}
                            <span>{hit.sessionId.slice(0, 12)}</span>
                          </button>
                        </div>
                      </article>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </section>

        {/* Right L3 Context Inspector / Memory Overview Dashboard */}
        <aside className="gm-inspector-pane">
          {!selected ? (
            <div className="gm-dashboard">
              <div className="gm-dash-hero">
                <div className="gm-inspector-emblem">
                  <Brain size={22} />
                </div>
                <div className="gm-dash-hero-copy">
                  <div className="gm-dash-title">{t.sessiongraph.inspectorEmptyTitle}</div>
                  <div className="gm-dash-sub">{t.sessiongraph.inspectorEmptyDesc}</div>
                </div>
              </div>

              {status?.indexed && (
                <>
                  {/* 4-Card KPI Grid */}
                  <div className="gm-kpi-grid">
                    <div className="gm-kpi-card">
                      <span className="gm-kpi-label">{t.sessiongraph.metricSessions}</span>
                      <span className="gm-kpi-val mono">
                        {status.sessions.toLocaleString()}
                      </span>
                    </div>
                    <div className="gm-kpi-card accent">
                      <span className="gm-kpi-label">{t.sessiongraph.metricDigests}</span>
                      <span className="gm-kpi-val mono">
                        {(status.digests ?? 0).toLocaleString()}
                      </span>
                    </div>
                    <div className="gm-kpi-card">
                      <span className="gm-kpi-label">{t.sessiongraph.metricWorkspaces}</span>
                      <span className="gm-kpi-val mono">
                        {status.workspaces.toLocaleString()}
                      </span>
                    </div>
                    <div className="gm-kpi-card">
                      <span className="gm-kpi-label">{t.sessiongraph.metricSize}</span>
                      <span className="gm-kpi-val mono">{formatBytes(status.bytes)}</span>
                    </div>
                  </div>

                  {/* Cross-Harness Source Distribution */}
                  {sourceStats.length > 0 && (
                    <div className="gm-source-map">
                      <div className="gm-section-head">
                        <span className="gm-section-label">{t.sessiongraph.sourceMapTitle}</span>
                        {status.indexedAt && (
                          <span className="gm-dash-sync mono">
                            {fmt(t.sessiongraph.lastSyncedLabel, {
                              time: formatDateTime(status.indexedAt, resolvedLocale),
                            })}
                          </span>
                        )}
                      </div>

                      <div className="gm-stacked-bar" aria-hidden="true">
                        {sourceStats.map((st) => {
                          const pct =
                            totalSourceSessions > 0
                              ? (st.sessions / totalSourceSessions) * 100
                              : 0;
                          if (pct <= 0) return null;
                          return (
                            <div
                              key={st.source}
                              className="gm-stacked-seg"
                              style={{
                                width: `${Math.max(pct, 1.2)}%`,
                                background: SOURCE_COLOR_VAR[st.source] ?? "var(--text-muted)",
                              }}
                              title={`${sourceLabel(st.source)}: ${st.sessions}`}
                            />
                          );
                        })}
                      </div>

                      <div className="gm-dist-list">
                        {sourceStats.map((st) => {
                          const pct =
                            totalSourceSessions > 0
                              ? (st.sessions / totalSourceSessions) * 100
                              : 0;
                          const color = SOURCE_COLOR_VAR[st.source] ?? "var(--text-muted)";
                          const active = sourceFilter === st.source;
                          return (
                            <button
                              key={st.source}
                              type="button"
                              className={`gm-dist-row ${active ? "active" : ""}`}
                              onClick={() => handleSourceChange(active ? "" : st.source)}
                            >
                              <span className="gm-dist-name">
                                <span className="gm-source-dot" style={{ background: color }} />
                                <span>{sourceLabel(st.source)}</span>
                              </span>
                              <span className="gm-dist-bar-wrap">
                                <span
                                  className="gm-dist-bar-fill"
                                  style={{ width: `${Math.max(pct, 2)}%`, background: color }}
                                />
                              </span>
                              <span className="gm-dist-num mono">
                                {st.sessions}
                                {st.digests > 0 ? ` · ${st.digests}` : ""}
                              </span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </>
              )}

              {/* Compact L1-L2-L3 Stack */}
              <div className="gm-tier-stack">
                <div className="gm-tier-item">
                  <div className="gm-tier-badge t1 mono">L1</div>
                  <div className="gm-tier-copy">
                    <div className="gm-tier-title">{t.sessiongraph.inspectorLayer1Title}</div>
                    <div className="gm-tier-desc">{t.sessiongraph.inspectorLayer1Desc}</div>
                  </div>
                </div>
                <div className="gm-tier-item">
                  <div className="gm-tier-badge t2 mono">L2</div>
                  <div className="gm-tier-copy">
                    <div className="gm-tier-title">{t.sessiongraph.inspectorLayer2Title}</div>
                    <div className="gm-tier-desc">{t.sessiongraph.inspectorLayer2Desc}</div>
                  </div>
                </div>
                <div className="gm-tier-item">
                  <div className="gm-tier-badge t3 mono">L3</div>
                  <div className="gm-tier-copy">
                    <div className="gm-tier-title">{t.sessiongraph.inspectorLayer3Title}</div>
                    <div className="gm-tier-desc">{t.sessiongraph.inspectorLayer3Desc}</div>
                  </div>
                </div>
              </div>

              <div className="gm-dash-footer mono">{t.sessiongraph.keyboardHint}</div>
            </div>
          ) : (
            <>
              <div className="gm-inspector-head">
                <div className="gm-inspector-title-row">
                  <button
                    type="button"
                    className="btn btn-sm gm-back-btn"
                    onClick={handleCloseInspector}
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
                  <button
                    type="button"
                    className="gm-icon-close"
                    title={t.sessiongraph.inspectorCloseBtn}
                    onClick={handleCloseInspector}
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
                    onClick={() => void copyText(`insp:${selected.sessionId}`, selected.sessionId)}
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
                      onClick={() => setInspectorTab("context")}
                    >
                      <Layers size={12} />
                      <span>{t.sessiongraph.inspectorTabContext}</span>
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={inspectorTab === "files"}
                      className={`gm-insp-tab ${inspectorTab === "files" ? "active" : ""}`}
                      onClick={() => setInspectorTab("files")}
                    >
                      <FileCode2 size={12} />
                      <span>{t.sessiongraph.inspectorTabFiles}</span>
                      {sessionFiles && sessionFiles.length > 0 && (
                        <span className="gm-tab-count mono">{sessionFiles.length}</span>
                      )}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={inspectorTab === "lineage"}
                      className={`gm-insp-tab ${inspectorTab === "lineage" ? "active" : ""}`}
                      onClick={() => setInspectorTab("lineage")}
                    >
                      <GitBranch size={12} />
                      <span>{t.sessiongraph.inspectorTabLineage}</span>
                      {lineageCount > 0 && (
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
                          onClick={() => scrollToAnchor(true)}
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
                          void copyText(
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
                                className={`gm-mini-seg-btn mono ${
                                  windowTurns === n ? "active" : ""
                                }`}
                                disabled={inspectorLoading}
                                onClick={() => void fetchInspector(selected, { turns: n })}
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
                              onClick={() => void fetchInspector(selected, { maxChars: opt.value })}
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
                          disabled={inspectorLoading || inspectorLoadingMore}
                          onChange={() =>
                            void fetchInspector(selected, { foldTools: !inspectorFoldTools })
                          }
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
                  ) : !sessionFiles || sessionFiles.length === 0 ? (
                    <div className="gm-empty-inline">{t.sessiongraph.filesEmpty}</div>
                  ) : (
                    <div className="gm-card-list">
                      {sessionFiles.map((file) => (
                        <div key={file.path} className="gm-session-file-row">
                          <div className="gm-session-file-main">
                            <FileCode2
                              size={13}
                              style={{ color: "var(--purple)", flexShrink: 0 }}
                            />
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
                              onClick={() => handleTraceFile(file.path)}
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
                                handleSelectSessionById(
                                  anc.sessionId,
                                  anc.source,
                                  anc.title || t.sessiongraph.untitledSession,
                                  anc.workspace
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
                          <div className="gm-section-label">
                            {t.sessiongraph.lineageDescendants}
                          </div>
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
                  <div className="gm-inspector-error">
                    <span>{inspectorError}</span>
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={!online}
                      onClick={() => void fetchInspector(selected)}
                    >
                      <RefreshCw size={12} />
                      <span>{t.app.retry}</span>
                    </button>
                  </div>
                ) : inspectorData ? (
                  <>
                    {inspectorError && (
                      <div className="gm-inspector-error">
                        <span>{inspectorError}</span>
                      </div>
                    )}
                    {inspectorData.entries.length === 0 ? (
                      <div className="gm-empty-inline">{t.sessiongraph.windowEmpty}</div>
                    ) : (
                      <div className="gm-transcript">
                        {inspectorData.entries.map((entry, idx) => {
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
                                      onClick={() => void copyText(copyMsgKey, entry.text)}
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
                                      {summary?.path && (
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
                                      onClick={() =>
                                        void handleToggleRawEvent(entryKey, eventSeq)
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
                                    <div className="gm-folded-error mono">
                                      {summary.errorHint}
                                    </div>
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
                                            onClick={() =>
                                              void handleToggleRawEvent(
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
                                          <div className="gm-raw-head mono">
                                            <span>{`${evState.event.type} · seq #${evState.event.seq}`}</span>
                                            <button
                                              type="button"
                                              className={`gm-id-btn mono ${
                                                copiedKey === copyEvKey ? "copied" : ""
                                              }`}
                                              onClick={() =>
                                                void copyText(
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
                              ) : (
                                <div
                                  className={`gm-msg-text ${
                                    entry.kind === "tool" || entry.kind === "tool_result"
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

                    {inspectorData.truncated && inspectorData.nextSeq != null && (
                      <div className="gm-inspector-footer">
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={!online || inspectorLoading || inspectorLoadingMore}
                          onClick={() => void handleLoadMoreWindow()}
                        >
                          {inspectorLoadingMore && <RefreshCw size={12} className="spin" />}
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
          )}
        </aside>
      </div>
    </div>
  );
};
