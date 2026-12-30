import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDownUp,
  Check,
  Copy,
  Layers,
  RefreshCw,
  Search,
  Terminal,
  Trash2,
  X,
} from "lucide-react";
import { toast } from "sonner";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import { api, formatBytes } from "../api";
import { TimelinePanel } from "../features/logs/view/TimelinePanel";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  CommandLogEntry,
  CommandLogsResponse,
  DaemonLogsResponse,
} from "../types";

export { LogsPage } from "../features/logs";
export type { LogsDataSource, LogsPageProps } from "../features/logs";

interface LogsViewProps {
  online: boolean;
  liveEntry: CommandLogEntry | null;
  clearSignal: number;
}

type LogsSubTab = "commands" | "daemon" | "timeline";
type CommandFilterKind =
  | "all"
  | "cli"
  | "mcp"
  | "hook"
  | "worker"
  | "ok"
  | "failed";
type DaemonLevel = "INFO" | "WARN" | "ERROR" | "DEBUG" | "RAW";
type DaemonLevelFilter = "ALL" | "INFO" | "WARN" | "ERROR";

interface ParsedDaemonField {
  key: string;
  value: string;
}

interface ParsedDaemonLine {
  raw: string;
  tsMs: number | null;
  tsLabel: string;
  level: DaemonLevel;
  message: string;
  fields: ParsedDaemonField[];
  signature: string;
}

interface GroupedDaemonLine {
  entry: ParsedDaemonLine;
  count: number;
  firstTs: string;
  lastTs: string;
  rawLines: string[];
}

const ISO_TS_PREFIX_RE =
  /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2}))\s+(.*)$/;
const LEVEL_PREFIX_RE = /^(ERROR|WARN|INFO|DEBUG|TRACE)\s+(.*)$/;
const KV_PAIR_RE = /([A-Za-z_][A-Za-z0-9_.-]*)=("(?:\\.|[^"])*"|\S+)/g;

function formatLogTime(tsMs: number): string {
  if (!tsMs) return "—";
  const d = new Date(tsMs);
  const mo = String(d.getMonth() + 1).padStart(2, "0");
  const da = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  const ms = String(d.getMilliseconds()).padStart(3, "0");
  return `${mo}-${da} ${hh}:${mm}:${ss}.${ms}`;
}

function formatFullDateTime(tsMs: number, locale: string): string {
  if (!tsMs) return "—";
  return new Date(tsMs).toLocaleString(locale, {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function stripOuterQuotes(v: string): string {
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) {
    return v.slice(1, -1);
  }
  return v;
}

function parseDaemonLogLine(raw: string): ParsedDaemonLine {
  let rest = raw.trimEnd();
  let tsMs: number | null = null;
  let tsLabel = "—";

  const tsMatch = ISO_TS_PREFIX_RE.exec(rest);
  if (tsMatch) {
    const parsed = Date.parse(tsMatch[1]);
    if (!Number.isNaN(parsed)) {
      tsMs = parsed;
      tsLabel = formatLogTime(parsed);
    } else {
      tsLabel = tsMatch[1];
    }
    rest = tsMatch[2].trimStart();
  }

  let level: DaemonLevel = "RAW";
  const lvlMatch = LEVEL_PREFIX_RE.exec(rest);
  if (lvlMatch) {
    const token = lvlMatch[1];
    level = token === "TRACE" ? "DEBUG" : (token as DaemonLevel);
    rest = lvlMatch[2].trimStart();
  } else if (/\bERROR\b/.test(rest)) {
    level = "ERROR";
  } else if (/\bWARN\b/.test(rest)) {
    level = "WARN";
  }

  const fields: ParsedDaemonField[] = [];
  let message = rest;
  const firstKv = /(?:\s|^)([A-Za-z_][A-Za-z0-9_.-]*)=/.exec(rest);
  if (firstKv) {
    const kvStart = firstKv.index + (rest[firstKv.index] === " " ? 1 : 0);
    message = rest.slice(0, kvStart).trim();
    const kvStr = rest.slice(kvStart);
    KV_PAIR_RE.lastIndex = 0;
    let m: RegExpExecArray | null;
    while ((m = KV_PAIR_RE.exec(kvStr)) !== null) {
      const key = m[1];
      if (key === "error") {
        const valStart = m.index + key.length + 1;
        const val = kvStr.slice(valStart).trim();
        fields.push({ key, value: stripOuterQuotes(val) });
        break;
      }
      fields.push({ key, value: stripOuterQuotes(m[2]) });
    }
    if (!message && fields.length > 0) {
      message = rest;
    }
  }

  const sig = `${level}\u0000${message}\u0000${fields
    .map((f) => `${f.key}=${f.value}`)
    .join("\u0001")}`;

  return {
    raw,
    tsMs,
    tsLabel,
    level,
    message,
    fields,
    signature: sig,
  };
}

function previewLine(entry: CommandLogEntry): string {
  const raw = (entry.error || entry.output || "").trim();
  if (!raw) return "";
  const firstLine = raw.split(/\r?\n/)[0] ?? "";
  return firstLine.length > 140 ? `${firstLine.slice(0, 140)}…` : firstLine;
}

function isMcpSource(source: string): boolean {
  return source === "mcp" || source.startsWith("mcp:");
}

function sourceBadgeTone(source: string): string {
  if (isMcpSource(source)) return "bg-primary/12 text-primary";
  if (source === "cli" || source === "daemon")
    return "bg-sky-500/12 text-sky-700 dark:text-sky-300";
  if (source.startsWith("worker:"))
    return "bg-violet-500/12 text-violet-700 dark:text-violet-300";
  if (source === "hook")
    return "bg-amber-500/12 text-amber-700 dark:text-amber-300";
  return "bg-muted text-muted-foreground";
}

function daemonBadgeTone(level: DaemonLevel): string {
  if (level === "ERROR")
    return "bg-destructive/15 text-destructive";
  if (level === "WARN")
    return "bg-amber-500/15 text-amber-700 dark:text-amber-300";
  if (level === "INFO")
    return "bg-primary/12 text-primary";
  if (level === "DEBUG")
    return "bg-muted text-muted-foreground";
  return "bg-muted/70 text-muted-foreground";
}

function matchesCommandFilter(
  entry: CommandLogEntry,
  kind: CommandFilterKind,
  query: string
): boolean {
  if (kind === "cli" && entry.source !== "cli" && entry.source !== "daemon") {
    return false;
  }
  if (kind === "mcp" && !isMcpSource(entry.source)) return false;
  if (kind === "hook" && entry.source !== "hook") return false;
  if (kind === "worker" && !entry.source.startsWith("worker:")) return false;
  if (kind === "ok" && !entry.ok) return false;
  if (kind === "failed" && entry.ok) return false;
  const needle = query.trim().toLowerCase();
  if (!needle) return true;
  return (
    entry.command_line.toLowerCase().includes(needle) ||
    entry.command.toLowerCase().includes(needle) ||
    entry.output.toLowerCase().includes(needle) ||
    (entry.error ?? "").toLowerCase().includes(needle) ||
    (entry.cwd ?? "").toLowerCase().includes(needle) ||
    entry.source.toLowerCase().includes(needle)
  );
}

function buildCommandQueryParams(kind: CommandFilterKind, query: string): {
  query?: string;
  source?: string;
  ok?: boolean;
} {
  const q = query.trim() || undefined;
  let source: string | undefined;
  let ok: boolean | undefined;
  if (
    kind === "cli" ||
    kind === "mcp" ||
    kind === "hook" ||
    kind === "worker"
  ) {
    source = kind;
  } else if (kind === "ok") {
    ok = true;
  } else if (kind === "failed") {
    ok = false;
  }
  return { query: q, source, ok };
}

function extractPrettyToolArgs(entry: CommandLogEntry): string | null {
  if (!isMcpSource(entry.source)) return null;
  const raw = entry.argv.length >= 3 ? entry.argv[2] : "";
  if (!raw || raw === "{}") return null;
  const trimmed = raw.trim();
  if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
    try {
      return JSON.stringify(JSON.parse(trimmed), null, 2);
    } catch {
      return trimmed;
    }
  }
  return trimmed;
}

export const LogsView: React.FC<LogsViewProps> = ({
  online,
  liveEntry,
  clearSignal,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [subTab, setSubTab] = useState<LogsSubTab>("commands");
  const [filterKind, setFilterKind] = useState<CommandFilterKind>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [commandLogs, setCommandLogs] = useState<CommandLogsResponse | null>(
    null
  );
  const [selectedId, setSelectedId] = useState<string>("");
  const [loadingCommands, setLoadingCommands] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const [daemonData, setDaemonData] = useState<DaemonLogsResponse | null>(null);
  const [daemonLines, setDaemonLines] = useState<number>(200);
  const [daemonQuery, setDaemonQuery] = useState("");
  const [debouncedDaemonQuery, setDebouncedDaemonQuery] = useState("");
  const [daemonLevelFilter, setDaemonLevelFilter] =
    useState<DaemonLevelFilter>("ALL");
  const [daemonNewestFirst, setDaemonNewestFirst] = useState(true);
  const [collapseRepeats, setCollapseRepeats] = useState(true);
  const [loadingDaemon, setLoadingDaemon] = useState(false);

  const cmdReqSeqRef = useRef(0);
  const daemonReqSeqRef = useRef(0);
  const daemonViewerRef = useRef<HTMLDivElement | null>(null);
  const activeFilterRef = useRef({ filterKind, debouncedQuery });
  activeFilterRef.current = { filterKind, debouncedQuery };

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedQuery(searchQuery);
    }, 300);
    return () => window.clearTimeout(timer);
  }, [searchQuery]);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedDaemonQuery(daemonQuery);
    }, 300);
    return () => window.clearTimeout(timer);
  }, [daemonQuery]);

  const fetchCommands = useCallback(
    async (kind: CommandFilterKind, query: string, beforeSeq?: number) => {
      if (!online) return;
      const reqId = ++cmdReqSeqRef.current;
      if (beforeSeq != null) {
        setLoadingMore(true);
      } else {
        setLoadingCommands(true);
      }
      try {
        const filters = buildCommandQueryParams(kind, query);
        const res = await api.getCommandLogs({
          limit: 200,
          before_seq: beforeSeq,
          ...filters,
        });
        if (reqId !== cmdReqSeqRef.current) return;

        setCommandLogs((prev) => {
          if (beforeSeq != null && prev) {
            const seen = new Set(prev.entries.map((e) => e.id));
            const merged = [...prev.entries];
            for (const item of res.entries) {
              if (!seen.has(item.id)) {
                seen.add(item.id);
                merged.push(item);
              }
            }
            return {
              ...res,
              entries: merged,
            };
          }
          if (prev && prev.entries.length > 0 && res.entries.length > 0) {
            const snapshotHeadSeq = res.entries[0].seq;
            const newerLive = prev.entries.filter(
              (e) =>
                e.seq > snapshotHeadSeq &&
                matchesCommandFilter(e, kind, query) &&
                !res.entries.some((r) => r.id === e.id)
            );
            if (newerLive.length > 0) {
              return {
                ...res,
                entries: [...newerLive, ...res.entries],
              };
            }
          }
          return res;
        });
      } catch (err) {
        if (reqId === cmdReqSeqRef.current) {
          toast.error(err instanceof Error ? err.message : String(err));
        }
      } finally {
        if (reqId === cmdReqSeqRef.current) {
          setLoadingCommands(false);
          setLoadingMore(false);
        }
      }
    },
    [online]
  );

  const fetchDaemon = useCallback(
    async (lines: number, query: string) => {
      if (!online) return;
      const reqId = ++daemonReqSeqRef.current;
      setLoadingDaemon(true);
      try {
        const res = await api.getDaemonLogs({
          lines,
          query: query.trim() || undefined,
        });
        if (reqId !== daemonReqSeqRef.current) return;
        setDaemonData(res);
      } catch (err) {
        if (reqId === daemonReqSeqRef.current) {
          toast.error(err instanceof Error ? err.message : String(err));
        }
      } finally {
        if (reqId === daemonReqSeqRef.current) {
          setLoadingDaemon(false);
        }
      }
    },
    [online]
  );

  useEffect(() => {
    if (!online || subTab !== "commands") return;
    void fetchCommands(filterKind, debouncedQuery);
  }, [online, subTab, filterKind, debouncedQuery, fetchCommands]);

  useEffect(() => {
    if (!online || subTab !== "daemon") return;
    void fetchDaemon(daemonLines, debouncedDaemonQuery);
  }, [online, subTab, daemonLines, debouncedDaemonQuery, fetchDaemon]);

  useEffect(() => {
    if (!liveEntry) return;
    setCommandLogs((prev) => {
      if (!prev) return prev;
      const alreadyPresent = prev.entries.some((e) => e.id === liveEntry.id);
      const nextTotal = alreadyPresent
        ? prev.total_count
        : prev.total_count + 1;
      const { filterKind: curKind, debouncedQuery: curQuery } =
        activeFilterRef.current;
      if (!matchesCommandFilter(liveEntry, curKind, curQuery)) {
        return { ...prev, total_count: nextTotal };
      }
      if (alreadyPresent) return prev;
      const nextEntries = [liveEntry, ...prev.entries].slice(0, 500);
      return {
        ...prev,
        total_count: nextTotal,
        filtered_count: (prev.filtered_count ?? prev.entries.length) + 1,
        entries: nextEntries,
      };
    });
  }, [liveEntry]);

  useEffect(() => {
    if (clearSignal === 0) return;
    cmdReqSeqRef.current++;
    setLoadingCommands(false);
    setLoadingMore(false);
    setSelectedId("");
    setCommandLogs((prev) =>
      prev
        ? {
            ...prev,
            total_count: 0,
            filtered_count: 0,
            has_more: false,
            entries: [],
          }
        : prev
    );
  }, [clearSignal]);

  const entries = commandLogs?.entries ?? [];

  useEffect(() => {
    if (entries.length === 0) {
      if (selectedId) setSelectedId("");
      return;
    }
    if (!entries.some((e) => e.id === selectedId)) {
      setSelectedId(entries[0].id);
    }
  }, [entries, selectedId]);

  const selectedEntry = useMemo(
    () => entries.find((e) => e.id === selectedId) ?? entries[0] ?? null,
    [entries, selectedId]
  );

  const selectedToolArgs = useMemo(
    () => (selectedEntry ? extractPrettyToolArgs(selectedEntry) : null),
    [selectedEntry]
  );

  const parsedDaemonLines = useMemo(
    () => (daemonData?.lines ?? []).map(parseDaemonLogLine),
    [daemonData]
  );

  const daemonLevelCounts = useMemo(() => {
    const counts = { ALL: parsedDaemonLines.length, INFO: 0, WARN: 0, ERROR: 0 };
    for (const item of parsedDaemonLines) {
      if (item.level === "INFO") counts.INFO += 1;
      else if (item.level === "WARN") counts.WARN += 1;
      else if (item.level === "ERROR") counts.ERROR += 1;
    }
    return counts;
  }, [parsedDaemonLines]);

  const groupedDaemonRows = useMemo<GroupedDaemonLine[]>(() => {
    const ordered = daemonNewestFirst
      ? [...parsedDaemonLines].reverse()
      : parsedDaemonLines;
    const levelFiltered =
      daemonLevelFilter === "ALL"
        ? ordered
        : ordered.filter((item) => item.level === daemonLevelFilter);

    if (!collapseRepeats) {
      return levelFiltered.map((entry) => ({
        entry,
        count: 1,
        firstTs: entry.tsLabel,
        lastTs: entry.tsLabel,
        rawLines: [entry.raw],
      }));
    }

    const groups: GroupedDaemonLine[] = [];
    for (const item of levelFiltered) {
      const prev = groups[groups.length - 1];
      if (prev && prev.entry.signature === item.signature) {
        prev.count += 1;
        prev.lastTs = item.tsLabel;
        prev.rawLines.push(item.raw);
      } else {
        groups.push({
          entry: item,
          count: 1,
          firstTs: item.tsLabel,
          lastTs: item.tsLabel,
          rawLines: [item.raw],
        });
      }
    }
    return groups;
  }, [
    parsedDaemonLines,
    daemonNewestFirst,
    daemonLevelFilter,
    collapseRepeats,
  ]);

  useEffect(() => {
    const el = daemonViewerRef.current;
    if (!el || !daemonData) return;
    el.scrollTop = daemonNewestFirst ? 0 : el.scrollHeight;
  }, [daemonNewestFirst, daemonData]);

  const handleClearLogs = async () => {
    cmdReqSeqRef.current++;
    setLoadingCommands(false);
    setLoadingMore(false);
    try {
      await api.clearCommandLogs();
      setConfirmClear(false);
      setSelectedId("");
      toast.info(t.logs.clearedToast);
      await fetchCommands(filterKind, debouncedQuery);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleCopy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1500);
    } catch {
      // Ignore clipboard permission failures
    }
  };

  const handleLoadMore = () => {
    const last = entries[entries.length - 1];
    if (!last || loadingMore || !commandLogs?.has_more) return;
    void fetchCommands(filterKind, debouncedQuery, last.seq);
  };

  const filteredTotal = commandLogs?.filtered_count ?? entries.length;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background text-foreground">
      <Tabs
        value={subTab}
        onValueChange={(v) => setSubTab(v as LogsSubTab)}
        className="flex min-h-0 flex-1 flex-col"
      >
        {/* Top bar */}
        <header className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-5 py-3">
          <TabsList className="h-8 bg-muted p-0.5">
            <TabsTrigger value="commands" className="h-7 gap-1.5 px-3 text-xs">
              <Terminal className="h-3.5 w-3.5" />
              {t.logs.tabCommands}
            </TabsTrigger>
            <TabsTrigger value="daemon" className="h-7 px-3 text-xs">
              {t.logs.tabDaemon}
            </TabsTrigger>
            <TabsTrigger value="timeline" className="h-7 px-3 text-xs">
              {resolvedLocale === "zh-CN" ? "时间线" : "Timeline"}
            </TabsTrigger>
          </TabsList>

          {subTab === "commands" && (
            <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
              <span className="inline-flex items-center gap-1.5 font-medium">
                <span
                  className={cn(
                    "h-1.5 w-1.5 rounded-full",
                    online ? "bg-emerald-500" : "bg-muted-foreground/50"
                  )}
                />
                {online ? t.logs.liveBadge : t.logs.offlineBadge}
              </span>
              {commandLogs && (
                <span className="font-mono text-[11px]">
                  {fmt(t.logs.retentionSummary, {
                    count: commandLogs.total_count,
                    size: formatBytes(commandLogs.db_bytes),
                    days: commandLogs.retention_days,
                    cliMax: commandLogs.max_cli_entries,
                    hookMax: commandLogs.max_hook_entries,
                  })}
                </span>
              )}
            </div>
          )}
        </header>

        <TabsContent value="timeline" forceMount hidden={subTab !== "timeline"}
          className="min-h-0 flex-1 data-[state=inactive]:hidden">
          <div className="flex h-full min-h-0 flex-col gap-3 p-4">
            <TimelinePanel active={subTab === "timeline"} online={online} clearSignal={clearSignal} />
          </div>
        </TabsContent>

        {/* Commands Tab */}
        <TabsContent
          value="commands"
          className="mt-0 flex min-h-0 flex-1 flex-col data-[state=inactive]:hidden"
        >
          {/* Toolbar */}
          <div className="flex flex-wrap items-center gap-2.5 border-b border-border px-5 py-2.5">
            <div className="relative min-w-[200px] flex-1 max-w-xs">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
              <Input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder={t.logs.searchPlaceholder}
                className="h-8 pl-8 pr-7 font-mono text-xs"
              />
              {searchQuery && (
                <button
                  type="button"
                  aria-label={resolvedLocale === "zh-CN" ? "清除搜索" : "Clear search"}
                  onClick={() => setSearchQuery("")}
                  className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
            </div>

            <div className="flex flex-wrap items-center gap-1 rounded-full bg-muted p-0.5">
              {(
                [
                  ["all", t.logs.filterAll],
                  ["cli", t.logs.filterCli],
                  ["mcp", t.logs.filterMcp],
                  ["hook", t.logs.filterHook],
                  ["worker", t.logs.filterWorker],
                  ["ok", t.logs.filterOk],
                  ["failed", t.logs.filterFailed],
                ] as Array<[CommandFilterKind, string]>
              ).map(([kind, label]) => {
                const active = filterKind === kind;
                return (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setFilterKind(kind)}
                    className={cn(
                      "h-6 rounded-full px-2.5 text-[11px] font-medium transition-colors",
                      active
                        ? "bg-card text-foreground shadow-sm"
                        : "text-muted-foreground hover:text-foreground"
                    )}
                  >
                    {label}
                  </button>
                );
              })}
            </div>

            <div className="ml-auto flex items-center gap-1">
              <Button
                variant="ghost"
                size="sm"
                className="h-8 px-2.5 text-xs"
                disabled={!online || loadingCommands}
                onClick={() => void fetchCommands(filterKind, debouncedQuery)}
              >
                <RefreshCw
                  className={cn(
                    "h-3.5 w-3.5",
                    loadingCommands && "animate-spin"
                  )}
                />
                {t.logs.refresh}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-8 px-2.5 text-xs text-muted-foreground hover:text-destructive"
                disabled={!online || (commandLogs?.total_count ?? 0) === 0}
                onClick={() => setConfirmClear(true)}
              >
                <Trash2 className="h-3.5 w-3.5" />
                {t.logs.clearLogs}
              </Button>
            </div>
          </div>

          {/* Split pane */}
          <div className="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-[minmax(320px,420px)_1fr]">
            {/* Left log list */}
            <div className="min-h-0 overflow-y-auto border-b border-border lg:border-b-0 lg:border-r">
              {entries.length === 0 ? (
                <div className="flex h-full min-h-[200px] items-center justify-center px-6 text-xs text-muted-foreground">
                  {t.logs.emptyCommands}
                </div>
              ) : (
                <div className="divide-y divide-border/60">
                  {entries.map((entry) => {
                    const preview = previewLine(entry);
                    const active = selectedEntry?.id === entry.id;
                    const mcp = isMcpSource(entry.source);
                    return (
                      <button
                        key={entry.id}
                        type="button"
                        onClick={() => setSelectedId(entry.id)}
                        className={cn(
                          "block w-full border-l-2 px-4 py-2.5 text-left transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-ring",
                          !entry.ok
                            ? active
                              ? "border-l-destructive bg-destructive/10"
                              : "border-l-destructive/75 bg-destructive/[0.04] hover:bg-destructive/[0.08]"
                            : active
                            ? "border-l-primary bg-primary/[0.08]"
                            : "border-l-transparent hover:bg-muted/50"
                        )}
                      >
                        <div className="flex items-center gap-1.5">
                          <Badge
                            variant="secondary"
                            className={cn(
                              "h-4.5 px-1.5 font-mono text-[10px]",
                              entry.ok
                                ? "bg-emerald-500/12 text-emerald-700 dark:text-emerald-400"
                                : "bg-destructive/15 text-destructive"
                            )}
                          >
                            {entry.ok
                              ? `OK ${entry.exit_code}`
                              : `ERR ${entry.exit_code}`}
                          </Badge>
                          <Badge
                            variant="secondary"
                            className={cn(
                              "h-4.5 px-1.5 font-mono text-[10px]",
                              sourceBadgeTone(entry.source)
                            )}
                          >
                            {entry.source}
                          </Badge>
                          <span className="ml-auto font-mono text-[10px] text-muted-foreground">
                            {formatLogTime(entry.timestamp_ms)}
                          </span>
                          <span className="font-mono text-[10px] text-muted-foreground/80">
                            {entry.duration_ms}ms
                          </span>
                        </div>
                        <div className="mt-1.5 truncate font-mono text-xs text-foreground">
                          {mcp ? entry.command_line : `$ ${entry.command_line}`}
                        </div>
                        {preview && (
                          <div className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
                            {preview}
                          </div>
                        )}
                      </button>
                    );
                  })}

                  {commandLogs?.has_more && (
                    <div className="flex justify-center py-3">
                      <Button
                        variant="ghost"
                        size="sm"
                        className="h-7 text-xs"
                        disabled={!online || loadingMore}
                        onClick={handleLoadMore}
                      >
                        {loadingMore
                          ? t.logs.loadingMore
                          : fmt(t.logs.loadMore, {
                              shown: entries.length,
                              total: filteredTotal,
                            })}
                      </Button>
                    </div>
                  )}
                </div>
              )}
            </div>

            {/* Right frameless detail pane */}
            <div className="min-h-0 overflow-y-auto px-6 py-5">
              {!selectedEntry ? (
                <div className="flex h-full min-h-[200px] items-center justify-center text-xs text-muted-foreground">
                  {t.logs.selectHint}
                </div>
              ) : (
                <div className="space-y-6">
                  <div className="flex flex-wrap items-start justify-between gap-3 border-b border-border pb-4">
                    <div className="min-w-0 flex-1 font-mono text-sm font-medium text-foreground break-words [overflow-wrap:anywhere]">
                      {isMcpSource(selectedEntry.source)
                        ? selectedEntry.command_line
                        : `$ ${selectedEntry.command_line}`}
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        variant="outline"
                        size="sm"
                        className="h-7 gap-1 px-2.5 text-xs"
                        onClick={() =>
                          void handleCopy("cmd", selectedEntry.command_line)
                        }
                      >
                        {copiedKey === "cmd" ? (
                          <Check className="h-3 w-3 text-emerald-500" />
                        ) : (
                          <Copy className="h-3 w-3" />
                        )}
                        {copiedKey === "cmd"
                          ? t.logs.copied
                          : t.logs.copyCommand}
                      </Button>
                      <Button
                        variant="outline"
                        size="sm"
                        className="h-7 gap-1 px-2.5 text-xs"
                        disabled={!selectedEntry.output && !selectedEntry.error}
                        onClick={() =>
                          void handleCopy(
                            "out",
                            selectedEntry.error
                              ? `${selectedEntry.output}\n\n[ERROR]\n${selectedEntry.error}`.trim()
                              : selectedEntry.output
                          )
                        }
                      >
                        {copiedKey === "out" ? (
                          <Check className="h-3 w-3 text-emerald-500" />
                        ) : (
                          <Copy className="h-3 w-3" />
                        )}
                        {copiedKey === "out"
                          ? t.logs.copied
                          : t.logs.copyOutput}
                      </Button>
                    </div>
                  </div>

                  {/* Frameless metadata strip */}
                  <dl className="grid grid-cols-2 gap-x-6 gap-y-3 text-xs sm:grid-cols-3">
                    <div>
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelTime}
                      </dt>
                      <dd className="mt-0.5 font-mono text-foreground">
                        {formatFullDateTime(
                          selectedEntry.timestamp_ms,
                          resolvedLocale
                        )}
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelSource}
                      </dt>
                      <dd className="mt-0.5 font-mono text-foreground">
                        {selectedEntry.source}
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelExitCode}
                      </dt>
                      <dd
                        className={cn(
                          "mt-0.5 font-mono",
                          selectedEntry.ok
                            ? "text-foreground"
                            : "font-medium text-destructive"
                        )}
                      >
                        {selectedEntry.exit_code}
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelDuration}
                      </dt>
                      <dd className="mt-0.5 font-mono text-foreground">
                        {selectedEntry.duration_ms} ms
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelPid}
                      </dt>
                      <dd className="mt-0.5 font-mono text-foreground">
                        {selectedEntry.pid}
                      </dd>
                    </div>
                    <div className="col-span-2 sm:col-span-3">
                      <dt className="text-[11px] text-muted-foreground">
                        {t.logs.labelCwd}
                      </dt>
                      <dd className="mt-0.5 font-mono text-foreground break-words [overflow-wrap:anywhere]">
                        {selectedEntry.cwd || "—"}
                      </dd>
                    </div>
                  </dl>

                  {selectedToolArgs && (
                    <section className="space-y-1.5">
                      <h3 className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
                        {t.logs.labelArguments}
                      </h3>
                      <pre className="overflow-x-auto rounded-lg bg-muted/45 p-3.5 font-mono text-xs leading-relaxed text-foreground">
                        {selectedToolArgs}
                      </pre>
                    </section>
                  )}

                  {selectedEntry.error && (
                    <section className="space-y-1.5">
                      <h3 className="text-[11px] font-medium uppercase tracking-wide text-destructive">
                        {t.logs.labelError}
                      </h3>
                      <pre className="overflow-x-auto rounded-r-lg border-l-2 border-l-destructive bg-destructive/[0.06] p-3.5 font-mono text-xs leading-relaxed text-destructive whitespace-pre-wrap break-words">
                        {selectedEntry.error}
                      </pre>
                    </section>
                  )}

                  <section className="space-y-1.5">
                    <h3 className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
                      {t.logs.labelOutput}
                    </h3>
                    <pre className="overflow-x-auto rounded-lg bg-muted/45 p-3.5 font-mono text-xs leading-relaxed text-foreground whitespace-pre-wrap break-words">
                      {selectedEntry.output || t.logs.noOutput}
                    </pre>
                  </section>
                </div>
              )}
            </div>
          </div>
        </TabsContent>

        {/* Daemon Tab */}
        <TabsContent
          value="daemon"
          className="mt-0 flex min-h-0 flex-1 flex-col data-[state=inactive]:hidden"
        >
          <div className="flex flex-wrap items-center gap-2.5 border-b border-border px-5 py-2.5">
            <div className="relative min-w-[200px] flex-1 max-w-xs">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
              <Input
                value={daemonQuery}
                onChange={(e) => setDaemonQuery(e.target.value)}
                placeholder={t.logs.daemonSearchPlaceholder}
                className="h-8 pl-8 pr-7 font-mono text-xs"
              />
              {daemonQuery && (
                <button
                  type="button"
                  aria-label={resolvedLocale === "zh-CN" ? "清除搜索" : "Clear search"}
                  onClick={() => setDaemonQuery("")}
                  className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
            </div>

            <div className="flex items-center gap-1 rounded-full bg-muted p-0.5">
              {(
                [
                  ["ALL", t.logs.daemonLevelAll, daemonLevelCounts.ALL],
                  ["INFO", "INFO", daemonLevelCounts.INFO],
                  ["WARN", "WARN", daemonLevelCounts.WARN],
                  ["ERROR", "ERROR", daemonLevelCounts.ERROR],
                ] as Array<[DaemonLevelFilter, string, number]>
              ).map(([lvl, label, cnt]) => {
                const active = daemonLevelFilter === lvl;
                return (
                  <button
                    key={lvl}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setDaemonLevelFilter(lvl)}
                    className={cn(
                      "h-6 rounded-full px-2.5 text-[11px] font-medium transition-colors",
                      active
                        ? "bg-card text-foreground shadow-sm"
                        : "text-muted-foreground hover:text-foreground"
                    )}
                  >
                    {label}
                    {cnt > 0 ? (
                      <span className="ml-1 font-mono text-[10px] opacity-70">
                        {cnt}
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </div>

            <div className="flex items-center gap-0.5 rounded-full bg-muted p-0.5">
              {[200, 500, 1000].map((n) => (
                <button
                  key={n}
                  type="button"
                  aria-pressed={daemonLines === n}
                  onClick={() => setDaemonLines(n)}
                  className={cn(
                    "h-6 rounded-full px-2.5 font-mono text-[11px] font-medium transition-colors",
                    daemonLines === n
                      ? "bg-card text-foreground shadow-sm"
                      : "text-muted-foreground hover:text-foreground"
                  )}
                >
                  {n}
                </button>
              ))}
            </div>

            <div className="ml-auto flex flex-wrap items-center gap-1">
              <Button
                variant={collapseRepeats ? "secondary" : "ghost"}
                size="sm"
                className="h-8 gap-1 px-2.5 text-xs"
                aria-pressed={collapseRepeats}
                onClick={() => setCollapseRepeats((v) => !v)}
              >
                <Layers className="h-3.5 w-3.5" />
                {t.logs.daemonCollapseDupes}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-8 gap-1 px-2.5 text-xs"
                onClick={() => setDaemonNewestFirst((v) => !v)}
              >
                <ArrowDownUp className="h-3.5 w-3.5" />
                {daemonNewestFirst
                  ? t.logs.daemonNewestFirst
                  : t.logs.daemonOldestFirst}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-8 gap-1 px-2.5 text-xs"
                disabled={!online || loadingDaemon}
                onClick={() =>
                  void fetchDaemon(daemonLines, debouncedDaemonQuery)
                }
              >
                <RefreshCw
                  className={cn("h-3.5 w-3.5", loadingDaemon && "animate-spin")}
                />
                {t.logs.refresh}
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="h-8 gap-1 px-2.5 text-xs"
                disabled={groupedDaemonRows.length === 0}
                onClick={() =>
                  void handleCopy(
                    "daemon",
                    groupedDaemonRows.flatMap((g) => g.rawLines).join("\n")
                  )
                }
              >
                {copiedKey === "daemon" ? (
                  <Check className="h-3.5 w-3.5 text-emerald-500" />
                ) : (
                  <Copy className="h-3.5 w-3.5" />
                )}
                {copiedKey === "daemon" ? t.logs.copied : t.logs.copyAll}
              </Button>
            </div>
          </div>

          {daemonData && (
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-muted/25 px-5 py-1.5 font-mono text-[11px] text-muted-foreground">
              <span className="truncate">
                {t.logs.daemonPathLabel}: {daemonData.log_path}
                {daemonData.truncated ? ` (${t.logs.daemonTruncatedNote})` : ""}
              </span>
              <span className="shrink-0">
                {debouncedDaemonQuery.trim()
                  ? fmt(t.logs.daemonMatchedLabel, {
                      shown: daemonData.lines.length,
                      matched:
                        daemonData.matched_lines ?? daemonData.lines.length,
                      total: daemonData.total_lines,
                    })
                  : fmt(t.logs.daemonLinesLabel, {
                      shown: daemonData.lines.length,
                      total: daemonData.total_lines,
                    })}
              </span>
            </div>
          )}

          <div
            ref={daemonViewerRef}
            className="min-h-0 flex-1 overflow-y-auto font-mono text-xs"
          >
            {groupedDaemonRows.length === 0 ? (
              <div className="flex h-full min-h-[200px] items-center justify-center text-xs text-muted-foreground">
                {t.logs.emptyDaemon}
              </div>
            ) : (
              <div className="divide-y divide-border/50">
                {groupedDaemonRows.map((group, idx) => {
                  const { entry, count, firstTs, lastTs, rawLines } = group;
                  const copyId = `dline-${idx}`;
                  return (
                    <div
                      key={`${idx}-${entry.tsLabel}`}
                      className={cn(
                        "group flex items-start gap-3 border-l-2 px-4 py-2 transition-colors hover:bg-muted/35",
                        entry.level === "ERROR"
                          ? "border-l-destructive bg-destructive/[0.05]"
                          : entry.level === "WARN"
                          ? "border-l-amber-500/80 bg-amber-500/[0.04]"
                          : "border-l-transparent"
                      )}
                    >
                      <span className="w-[126px] shrink-0 pt-0.5 text-[11px] text-muted-foreground tabular-nums">
                        {entry.tsLabel}
                      </span>
                      <Badge
                        variant="secondary"
                        className={cn(
                          "mt-0.5 h-4.5 w-[50px] shrink-0 justify-center px-1 text-[10px]",
                          daemonBadgeTone(entry.level)
                        )}
                      >
                        {entry.level}
                      </Badge>
                      <div className="min-w-0 flex-1 space-y-1">
                        <div className="leading-relaxed text-foreground break-words [overflow-wrap:anywhere]">
                          {entry.message}
                        </div>
                        {entry.fields.length > 0 && (
                          <div className="flex flex-wrap gap-x-3 gap-y-1 text-[11px]">
                            {entry.fields.map((f, fIdx) => (
                              <span
                                key={`${f.key}-${fIdx}`}
                                className={cn(
                                  "break-words [overflow-wrap:anywhere]",
                                  f.key === "error"
                                    ? "text-destructive"
                                    : "text-muted-foreground"
                                )}
                              >
                                <span className="opacity-70">{f.key}=</span>
                                <span className="text-foreground/90">
                                  {f.value}
                                </span>
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5 pt-0.5">
                        {count > 1 && (
                          <Badge
                            variant="secondary"
                            className="h-4.5 px-1.5 font-mono text-[10px]"
                            title={fmt(t.logs.daemonRepeatTooltip, {
                              count,
                              from: daemonNewestFirst ? lastTs : firstTs,
                              to: daemonNewestFirst ? firstTs : lastTs,
                            })}
                          >
                            ×{count}
                          </Badge>
                        )}
                        <Button
                          variant="ghost"
                          size="icon"
                          className={cn(
                            "h-6 w-6 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100",
                            copiedKey === copyId && "opacity-100"
                          )}
                          title={t.logs.daemonCopyLine}
                          aria-label={t.logs.daemonCopyLine}
                          onClick={() =>
                            void handleCopy(copyId, rawLines.join("\n"))
                          }
                        >
                          {copiedKey === copyId ? (
                            <Check className="h-3 w-3 text-emerald-500" />
                          ) : (
                            <Copy className="h-3 w-3" />
                          )}
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </TabsContent>
      </Tabs>

      {/* Confirm Clear Logs Dialog */}
      <AlertDialog open={confirmClear} onOpenChange={setConfirmClear}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t.logs.clearLogs}</AlertDialogTitle>
            <AlertDialogDescription>
              {t.logs.confirmClearPrompt}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t.logs.cancel}</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => void handleClearLogs()}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              {t.logs.confirmClearYes}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
};
