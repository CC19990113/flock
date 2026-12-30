import { useCallback, useEffect, useMemo, useReducer, useRef, useState, type KeyboardEvent } from "react";
import {
  ArrowDownUp,
  Check,
  Copy,
  Layers,
  RefreshCw,
  Search,
  Terminal,
  Trash2,
} from "lucide-react";
import { toast } from "sonner";
import { formatBytes } from "../../../api";
import { fmt } from "../../../i18n";
import { usePreferences } from "../../../PreferencesContext";
import type {
  CommandLogEntry,
  CommandLogsResponse,
  DaemonLogsResponse,
} from "../../../types";
import {
  filterLogs,
  initialLogPageState,
  reduceLogPage,
  type LogPageAction,
  type LogPageMode,
} from "../model";
import { VirtualLogList, type LogReadingAnchor } from "./VirtualLogList";
import styles from "./logs.module.css";
import { TimelinePanel } from "./TimelinePanel";

export interface CommandLogQuery {
  limit?: number;
  before_seq?: number;
  query?: string;
  command?: string;
  source?: string;
  ok?: boolean;
}

export interface LogsDataSource {
  getCommandLogs: (params?: CommandLogQuery) => Promise<CommandLogsResponse>;
  clearCommandLogs: () => Promise<{ cleared: boolean }>;
  getDaemonLogs: (params?: { lines?: number; query?: string }) => Promise<DaemonLogsResponse>;
}

export interface LogsPageProps {
  online: boolean;
  liveEntry?: CommandLogEntry | null;
  clearSignal?: number;
  dataSource: LogsDataSource;
}

type LogsSubTab = "commands" | "daemon" | "timeline";
type CommandSource = "cli" | "mcp" | "hook" | "worker";
type CommandFilterOption = "all" | CommandSource | boolean;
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

interface CommandFetchOptions {
  mode: LogPageMode;
  beforeSeq?: number;
  generation: number;
}

const ISO_TS_PREFIX_RE =
  /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2}))\s+(.*)$/;
const LEVEL_PREFIX_RE = /^(ERROR|WARN|INFO|DEBUG|TRACE)\s+(.*)$/;
const KV_PAIR_RE = /([A-Za-z_][A-Za-z0-9_.-]*)=("(?:\\.|[^"])*"|\S+)/g;

function formatLogTime(tsMs: number): string {
  if (!tsMs) return "—";
  const date = new Date(tsMs);
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const seconds = String(date.getSeconds()).padStart(2, "0");
  const millis = String(date.getMilliseconds()).padStart(3, "0");
  return `${month}-${day} ${hours}:${minutes}:${seconds}.${millis}`;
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

function stripOuterQuotes(value: string): string {
  return value.length >= 2 && value.startsWith('"') && value.endsWith('"')
    ? value.slice(1, -1)
    : value;
}

function parseDaemonLogLine(raw: string): ParsedDaemonLine {
  let rest = raw.trimEnd();
  let tsMs: number | null = null;
  let tsLabel = "—";
  const timestamp = ISO_TS_PREFIX_RE.exec(rest);
  if (timestamp) {
    const parsed = Date.parse(timestamp[1]);
    if (!Number.isNaN(parsed)) {
      tsMs = parsed;
      tsLabel = formatLogTime(parsed);
    } else {
      tsLabel = timestamp[1];
    }
    rest = timestamp[2].trimStart();
  }

  let level: DaemonLevel = "RAW";
  const levelMatch = LEVEL_PREFIX_RE.exec(rest);
  if (levelMatch) {
    level = levelMatch[1] === "TRACE" ? "DEBUG" : levelMatch[1] as DaemonLevel;
    rest = levelMatch[2].trimStart();
  } else if (/\bERROR\b/.test(rest)) {
    level = "ERROR";
  } else if (/\bWARN\b/.test(rest)) {
    level = "WARN";
  }

  const fields: ParsedDaemonField[] = [];
  let message = rest;
  const firstKeyValue = /(?:\s|^)([A-Za-z_][A-Za-z0-9_.-]*)=/.exec(rest);
  if (firstKeyValue) {
    const keyStart = firstKeyValue.index + (rest[firstKeyValue.index] === " " ? 1 : 0);
    message = rest.slice(0, keyStart).trim();
    const keyValues = rest.slice(keyStart);
    KV_PAIR_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = KV_PAIR_RE.exec(keyValues)) !== null) {
      const key = match[1];
      if (key === "error") {
        const valueStart = match.index + key.length + 1;
        fields.push({ key, value: stripOuterQuotes(keyValues.slice(valueStart).trim()) });
        break;
      }
      fields.push({ key, value: stripOuterQuotes(match[2]) });
    }
    if (!message && fields.length > 0) message = rest;
  }

  return {
    raw,
    tsMs,
    tsLabel,
    level,
    message,
    fields,
    signature: `${level}\u0000${message}\u0000${fields.map(field => `${field.key}=${field.value}`).join("\u0001")}`,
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

function logReducer(state: typeof initialLogPageState, action: LogPageAction) {
  return reduceLogPage(state, action);
}

function nextTab(current: LogsSubTab, key: string): LogsSubTab | null {
  const tabs: LogsSubTab[] = ["commands", "daemon", "timeline"];
  const index = tabs.indexOf(current);
  if (key === "Home") return tabs[0];
  if (key === "End") return tabs[tabs.length - 1];
  if (key === "ArrowRight" || key === "ArrowDown") return tabs[(index + 1) % tabs.length];
  if (key === "ArrowLeft" || key === "ArrowUp") return tabs[(index - 1 + tabs.length) % tabs.length];
  return null;
}

export function LogsPage({
  online,
  liveEntry = null,
  clearSignal = 0,
  dataSource,
}: LogsPageProps) {
  const { t, resolvedLocale } = usePreferences();
  const [state, dispatch] = useReducer(logReducer, initialLogPageState);
  const [subTab, setSubTab] = useState<LogsSubTab>("commands");
  const [source, setSource] = useState<CommandSource>();
  const [ok, setOk] = useState<boolean>();
  const [searchQuery, setSearchQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [commandMeta, setCommandMeta] = useState<CommandLogsResponse | null>(null);
  const [loadingMode, setLoadingMode] = useState<LogPageMode | null>(null);
  const loadingCommands = loadingMode === "replace";
  const loadingMore = loadingMode === "append";
  const [confirmClear, setConfirmClear] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [daemonData, setDaemonData] = useState<DaemonLogsResponse | null>(null);
  const [daemonLines, setDaemonLines] = useState(200);
  const [daemonQuery, setDaemonQuery] = useState("");
  const [debouncedDaemonQuery, setDebouncedDaemonQuery] = useState("");
  const [daemonLevelFilter, setDaemonLevelFilter] = useState<DaemonLevelFilter>("ALL");
  const [daemonNewestFirst, setDaemonNewestFirst] = useState(true);
  const [collapseRepeats, setCollapseRepeats] = useState(true);
  const [loadingDaemon, setLoadingDaemon] = useState(false);
  const generationRef = useRef(0);
  const requestSeqRef = useRef(0);
  const latestRequestRef = useRef<number | null>(null);
  const daemonRequestRef = useRef(0);
  // A signal already present on mount predates this page's first read.
  const lastClearSignalRef = useRef(clearSignal);
  const readingAnchorRef = useRef<LogReadingAnchor | null>(null);
  const tabRefs = useRef<Record<LogsSubTab, HTMLButtonElement | null>>({ commands: null, daemon: null, timeline: null });

  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedQuery(searchQuery), 300);
    return () => window.clearTimeout(timer);
  }, [searchQuery]);

  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedDaemonQuery(daemonQuery), 300);
    return () => window.clearTimeout(timer);
  }, [daemonQuery]);

  const commandFilter = useMemo(() => ({
    source, ok, query: debouncedQuery.trim() || undefined,
  }), [source, ok, debouncedQuery]);

  const fetchCommands = useCallback(async ({ mode, beforeSeq, generation }: CommandFetchOptions) => {
    if (!online || generation !== generationRef.current) return;
    const requestId = ++requestSeqRef.current;
    latestRequestRef.current = requestId;
    dispatch({ type: "request", requestId, generation, mode });
    setLoadingMode(mode);
    try {
      const response = await dataSource.getCommandLogs({
        limit: 200,
        ...commandFilter,
        before_seq: beforeSeq,
      });
      if (latestRequestRef.current !== requestId || generationRef.current !== generation) return;
      dispatch({ type: "page", requestId, generation, mode, page: response });
      setCommandMeta(response);
    } catch (error) {
      if (latestRequestRef.current === requestId) {
        toast.error(error instanceof Error ? error.message : String(error));
      }
    } finally {
      if (latestRequestRef.current === requestId) setLoadingMode(null);
    }
  }, [commandFilter, dataSource, online]);

  const invalidateCommands = useCallback(() => {
    const generation = ++generationRef.current;
    latestRequestRef.current = null;
    readingAnchorRef.current = null;
    dispatch({ type: "clear" });
    setLoadingMode(null);
    setCommandMeta(null);
    setConfirmClear(false);
    return generation;
  }, []);

  useEffect(() => {
    if (clearSignal === 0 || lastClearSignalRef.current === clearSignal) return;
    lastClearSignalRef.current = clearSignal;
    invalidateCommands();
  }, [clearSignal, invalidateCommands]);

  // Command history belongs to the page. Changing tabs only changes its viewport.
  const startCommandRefresh = useCallback(() => {
    const generation = ++generationRef.current;
    dispatch({ type: "filter", filter: commandFilter });
    if (!online) {
      latestRequestRef.current = null;
      setLoadingMode(null);
      return;
    }
    void fetchCommands({ mode: "replace", generation });
  }, [commandFilter, fetchCommands, online]);

  useEffect(startCommandRefresh, [startCommandRefresh]);

  const fetchDaemon = useCallback(async (lines: number, query: string) => {
    if (!online) return;
    const requestId = ++daemonRequestRef.current;
    setLoadingDaemon(true);
    try {
      const response = await dataSource.getDaemonLogs({ lines, query: query.trim() || undefined });
      if (daemonRequestRef.current === requestId) setDaemonData(response);
    } catch (error) {
      if (daemonRequestRef.current === requestId) {
        toast.error(error instanceof Error ? error.message : String(error));
      }
    } finally {
      if (daemonRequestRef.current === requestId) setLoadingDaemon(false);
    }
  }, [dataSource, online]);

  useEffect(() => {
    if (online && subTab === "daemon") void fetchDaemon(daemonLines, debouncedDaemonQuery);
  }, [daemonLines, debouncedDaemonQuery, fetchDaemon, online, subTab]);

  useEffect(() => {
    if (!liveEntry) return;
    dispatch({ type: "command_logged", payload: liveEntry });
  }, [liveEntry]);

  const visibleEntries = useMemo(
    () => filterLogs(state.entries, state.filter),
    [state.entries, state.filter],
  );
  const selectedEntry = useMemo(
    () => visibleEntries.find(entry => entry.id === state.selectedId) ?? null,
    [state.selectedId, visibleEntries],
  );
  const selectedToolArgs = useMemo(
    () => selectedEntry ? extractPrettyToolArgs(selectedEntry) : null,
    [selectedEntry],
  );

  const parsedDaemonLines = useMemo(
    () => (daemonData?.lines ?? []).map(parseDaemonLogLine),
    [daemonData],
  );
  const daemonLevelCounts = useMemo(() => {
    const counts = { ALL: parsedDaemonLines.length, INFO: 0, WARN: 0, ERROR: 0 };
    for (const entry of parsedDaemonLines) {
      if (entry.level === "INFO") counts.INFO += 1;
      if (entry.level === "WARN") counts.WARN += 1;
      if (entry.level === "ERROR") counts.ERROR += 1;
    }
    return counts;
  }, [parsedDaemonLines]);
  const groupedDaemonRows = useMemo<GroupedDaemonLine[]>(() => {
    const ordered = daemonNewestFirst ? [...parsedDaemonLines].reverse() : parsedDaemonLines;
    const filtered = daemonLevelFilter === "ALL"
      ? ordered
      : ordered.filter(entry => entry.level === daemonLevelFilter);
    if (!collapseRepeats) {
      return filtered.map(entry => ({ entry, count: 1, firstTs: entry.tsLabel, lastTs: entry.tsLabel, rawLines: [entry.raw] }));
    }
    const groups: GroupedDaemonLine[] = [];
    for (const entry of filtered) {
      const previous = groups[groups.length - 1];
      if (previous && previous.entry.signature === entry.signature) {
        previous.count += 1;
        previous.lastTs = entry.tsLabel;
        previous.rawLines.push(entry.raw);
      } else {
        groups.push({ entry, count: 1, firstTs: entry.tsLabel, lastTs: entry.tsLabel, rawLines: [entry.raw] });
      }
    }
    return groups;
  }, [collapseRepeats, daemonLevelFilter, daemonNewestFirst, parsedDaemonLines]);

  const handleCopy = useCallback(async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(current => current === key ? null : current), 1500);
    } catch {
      // Clipboard permission failures leave the log view usable.
    }
  }, []);

  const handleLoadMore = useCallback(() => {
    const last = visibleEntries[visibleEntries.length - 1];
    if (!last || loadingMode !== null || !state.hasMore) return;
    void fetchCommands({
      mode: "append",
      beforeSeq: last.seq,
      generation: generationRef.current,
    });
  }, [fetchCommands, loadingMode, visibleEntries, state.hasMore]);

  const handleClearLogs = useCallback(async () => {
    const generation = invalidateCommands();
    try {
      await dataSource.clearCommandLogs();
      toast.info(t.logs.clearedToast);
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error));
    }
    void fetchCommands({ mode: "replace", generation });
  }, [dataSource, fetchCommands, invalidateCommands, t.logs.clearedToast]);

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const next = nextTab(subTab, event.key);
    if (!next) return;
    event.preventDefault();
    setSubTab(next);
    window.requestAnimationFrame(() => tabRefs.current[next]?.focus());
  };

  const toggleFilter = (option: CommandFilterOption) => {
    if (option === "all") {
      setSource(undefined);
      setOk(undefined);
    } else if (typeof option === "boolean") {
      setOk(current => current === option ? undefined : option);
    } else {
      setSource(current => current === option ? undefined : option);
    }
  };

  const filterOptions: Array<[CommandFilterOption, string]> = [
    ["all", t.logs.filterAll],
    ["cli", t.logs.filterCli],
    ["mcp", t.logs.filterMcp],
    ["hook", t.logs.filterHook],
    ["worker", t.logs.filterWorker],
    [true, t.logs.filterOk],
    [false, t.logs.filterFailed],
  ];

  const renderCommandRow = (entry: CommandLogEntry, selected: boolean) => (
    <div className={`${styles.row} ${selected ? styles.rowActive : ""} ${entry.ok ? "" : styles.rowFailed}`}>
      <div className={styles.rowTop}>
        <span className={`${styles.pill} ${entry.ok ? styles.pillSuccess : styles.pillDanger}`}>
          {entry.ok ? `OK ${entry.exit_code}` : `ERR ${entry.exit_code}`}
        </span>
        <span className={styles.pill}>{entry.source}</span>
        <span className={`${styles.rowTime} mono`}>{formatLogTime(entry.timestamp_ms)}</span>
        <span className="mono">{entry.duration_ms}ms</span>
      </div>
      <div className={`${styles.rowCommand} mono`}>
        {isMcpSource(entry.source) ? entry.command_line : `$ ${entry.command_line}`}
      </div>
      {previewLine(entry) && <div className={`${styles.rowPreview} mono`}>{previewLine(entry)}</div>}
    </div>
  );

  return (
    <div className={styles.page}>
      <div className={styles.header}>
        <div className={styles.tabList} role="tablist" aria-label={t.app.tabs.logs.title}>
          {(["commands", "daemon", "timeline"] as const).map(tab => (
            <button
              key={tab}
              ref={element => { tabRefs.current[tab] = element; }}
              type="button"
              role="tab"
              aria-selected={subTab === tab}
              tabIndex={subTab === tab ? 0 : -1}
              className={`${styles.tab} ${subTab === tab ? styles.tabActive : ""}`}
              onClick={() => setSubTab(tab)}
              onKeyDown={handleTabKeyDown}
            >
              {tab === "commands" && <Terminal size={13} aria-hidden="true" />}
              {tab === "commands" ? t.logs.tabCommands : tab === "daemon" ? t.logs.tabDaemon
                : resolvedLocale === "zh-CN" ? "时间线" : "Timeline"}
            </button>
          ))}
        </div>
        {subTab === "commands" && (
          <div className={styles.meta}>
            <span className={styles.status}>
              <span className={`${styles.statusDot} ${online ? styles.statusOnline : ""}`} aria-hidden="true" />
              {online ? t.logs.liveBadge : t.logs.offlineBadge}
            </span>
            {commandMeta && (
              <span className="mono">
                {fmt(t.logs.retentionSummary, {
                  count: commandMeta.total_count,
                  size: formatBytes(commandMeta.db_bytes),
                  days: commandMeta.retention_days,
                  cliMax: commandMeta.max_cli_entries,
                  hookMax: commandMeta.max_hook_entries,
                })}
              </span>
            )}
          </div>
        )}
      </div>

      <TimelinePanel active={subTab === "timeline"} online={online} clearSignal={clearSignal} />
      {subTab === "timeline" ? null : subTab === "commands" ? (
        <>
          <div className={styles.toolbar}>
            <label className={styles.search}>
              <span className="sr-only">{t.logs.searchPlaceholder}</span>
              <span className="input-with-icon">
                <Search size={14} aria-hidden="true" />
                <input
                  className="input"
                  type="search"
                  placeholder={t.logs.searchPlaceholder}
                  value={searchQuery}
                  onChange={event => setSearchQuery(event.target.value)}
                />
              </span>
            </label>
            <div className={styles.filterList} role="group" aria-label={t.app.tabs.logs.title}>
              {filterOptions.map(([option, label]) => {
                const pressed = option === "all"
                  ? source === undefined && ok === undefined
                  : option === source || option === ok;
                return (
                  <button
                    key={String(option)}
                    type="button"
                    aria-pressed={pressed}
                    className={`${styles.filter} ${pressed ? styles.filterActive : ""}`}
                    onClick={() => toggleFilter(option)}
                  >
                    {label}
                  </button>
                );
              })}
            </div>
            <div className={styles.actions}>
              <button
                type="button"
                className="btn ghost sm"
                disabled={!online || loadingCommands}
                onClick={startCommandRefresh}
              >
                <RefreshCw size={13} className={loadingCommands ? "spin" : ""} aria-hidden="true" />
                {t.logs.refresh}
              </button>
              {confirmClear ? (
                <div className={styles.confirm} role="group" aria-label={t.logs.confirmClearPrompt}>
                  <span>{t.logs.confirmClearPrompt}</span>
                  <button type="button" className="btn danger sm" onClick={() => void handleClearLogs()}>
                    {t.logs.confirmClearYes}
                  </button>
                  <button type="button" className="btn ghost sm" onClick={() => setConfirmClear(false)}>
                    {t.logs.cancel}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={!online || state.totalCount === 0}
                  onClick={() => setConfirmClear(true)}
                >
                  <Trash2 size={13} aria-hidden="true" />
                  {t.logs.clearLogs}
                </button>
              )}
            </div>
          </div>

          <div className={styles.split}>
            <div className={styles.panel}>
              <VirtualLogList
                rows={visibleEntries}
                readingAnchorRef={readingAnchorRef}
                selectedId={state.selectedId}
                onSelect={id => dispatch({ type: "select", id })}
                renderRow={renderCommandRow}
                empty={t.logs.emptyCommands}
                hasMore={state.hasMore}
                loadingMore={!online || loadingMode !== null}
                onLoadMore={handleLoadMore}
                loadMoreLabel={loadingMore
                  ? t.logs.loadingMore
                  : fmt(t.logs.loadMore, { shown: visibleEntries.length, total: state.filteredCount })}
                ariaLabel={t.logs.tabCommands}
              />
            </div>
            <div className={styles.panel}>
              {!selectedEntry ? (
                <div className={styles.empty}>{t.logs.selectHint}</div>
              ) : (
                <div className={styles.detail}>
                  <div className={styles.detailInner}>
                    <div className={styles.detailHead}>
                      <div className={`${styles.detailCommand} mono`}>
                        {isMcpSource(selectedEntry.source) ? selectedEntry.command_line : `$ ${selectedEntry.command_line}`}
                      </div>
                      <div className={styles.detailActions}>
                        <button
                          type="button"
                          className="btn ghost sm"
                          onClick={() => void handleCopy("cmd", selectedEntry.command_line)}
                        >
                          {copiedKey === "cmd" ? <Check size={12} /> : <Copy size={12} />}
                          {copiedKey === "cmd" ? t.logs.copied : t.logs.copyCommand}
                        </button>
                        <button
                          type="button"
                          className="btn ghost sm"
                          disabled={!selectedEntry.output && !selectedEntry.error}
                          onClick={() => void handleCopy(
                            "out",
                            selectedEntry.error
                              ? `${selectedEntry.output}\n\n[ERROR]\n${selectedEntry.error}`.trim()
                              : selectedEntry.output,
                          )}
                        >
                          {copiedKey === "out" ? <Check size={12} /> : <Copy size={12} />}
                          {copiedKey === "out" ? t.logs.copied : t.logs.copyOutput}
                        </button>
                      </div>
                    </div>
                    <div className={styles.detailMeta}>
                      <div className={styles.detailItem}>
                        <span className={styles.detailLabel}>{t.logs.labelTime}</span>
                        <span className="mono">{formatFullDateTime(selectedEntry.timestamp_ms, resolvedLocale)}</span>
                      </div>
                      <div className={styles.detailItem}>
                        <span className={styles.detailLabel}>{t.logs.labelSource}</span>
                        <span className="mono">{selectedEntry.source}</span>
                      </div>
                      <div className={styles.detailItem}>
                        <span className={styles.detailLabel}>{t.logs.labelExitCode}</span>
                        <span className="mono">{selectedEntry.exit_code}</span>
                      </div>
                      <div className={styles.detailItem}>
                        <span className={styles.detailLabel}>{t.logs.labelDuration}</span>
                        <span className="mono">{selectedEntry.duration_ms} ms</span>
                      </div>
                      <div className={styles.detailItem}>
                        <span className={styles.detailLabel}>{t.logs.labelPid}</span>
                        <span className="mono">{selectedEntry.pid}</span>
                      </div>
                      <div className={`${styles.detailItem} ${styles.detailItemWide}`}>
                        <span className={styles.detailLabel}>{t.logs.labelCwd}</span>
                        <span className="mono">{selectedEntry.cwd || "—"}</span>
                      </div>
                    </div>
                    {selectedToolArgs && (
                      <div className={styles.block}>
                        <strong className={styles.detailLabel}>{t.logs.labelArguments}</strong>
                        <pre className={`${styles.code} mono`}>{selectedToolArgs}</pre>
                      </div>
                    )}
                    {selectedEntry.error && (
                      <div className={styles.block}>
                        <strong className={styles.detailLabel}>{t.logs.labelError}</strong>
                        <pre className={`${styles.code} ${styles.codeError} mono`}>{selectedEntry.error}</pre>
                      </div>
                    )}
                    <div className={styles.block}>
                      <strong className={styles.detailLabel}>{t.logs.labelOutput}</strong>
                      <pre className={`${styles.code} mono`}>{selectedEntry.output || t.logs.noOutput}</pre>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </div>
        </>
      ) : (
        <>
          <div className={styles.daemonToolbar}>
            <label className={styles.search}>
              <span className="sr-only">{t.logs.daemonSearchPlaceholder}</span>
              <span className="input-with-icon">
                <Search size={14} aria-hidden="true" />
                <input
                  className="input"
                  type="search"
                  placeholder={t.logs.daemonSearchPlaceholder}
                  value={daemonQuery}
                  onChange={event => setDaemonQuery(event.target.value)}
                />
              </span>
            </label>
            <div className={styles.filterList} role="group" aria-label={t.logs.daemonLevelAll}>
              {(["ALL", "INFO", "WARN", "ERROR"] as const).map(level => (
                <button
                  key={level}
                  type="button"
                  aria-pressed={daemonLevelFilter === level}
                  className={`${styles.filter} ${daemonLevelFilter === level ? styles.filterActive : ""}`}
                  onClick={() => setDaemonLevelFilter(level)}
                >
                  {level === "ALL" ? t.logs.daemonLevelAll : level} {daemonLevelCounts[level] || ""}
                </button>
              ))}
            </div>
            <div className={styles.filterList}>
              {[200, 500, 1000].map(lines => (
                <button
                  key={lines}
                  type="button"
                  aria-pressed={daemonLines === lines}
                  className={`${styles.filter} ${daemonLines === lines ? styles.filterActive : ""}`}
                  onClick={() => setDaemonLines(lines)}
                >
                  {lines}
                </button>
              ))}
            </div>
            <div className={styles.actions}>
              <button type="button" className="btn ghost sm" aria-pressed={collapseRepeats} onClick={() => setCollapseRepeats(value => !value)}>
                <Layers size={13} aria-hidden="true" />
                {t.logs.daemonCollapseDupes}
              </button>
              <button type="button" className="btn ghost sm" onClick={() => setDaemonNewestFirst(value => !value)}>
                <ArrowDownUp size={13} aria-hidden="true" />
                {daemonNewestFirst ? t.logs.daemonNewestFirst : t.logs.daemonOldestFirst}
              </button>
              <button type="button" className="btn ghost sm" disabled={!online || loadingDaemon} onClick={() => void fetchDaemon(daemonLines, debouncedDaemonQuery)}>
                <RefreshCw size={13} className={loadingDaemon ? "spin" : ""} aria-hidden="true" />
                {t.logs.refresh}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={groupedDaemonRows.length === 0}
                onClick={() => void handleCopy("daemon", groupedDaemonRows.flatMap(group => group.rawLines).join("\n"))}
              >
                {copiedKey === "daemon" ? <Check size={12} /> : <Copy size={12} />}
                {copiedKey === "daemon" ? t.logs.copied : t.logs.copyAll}
              </button>
            </div>
          </div>
          {daemonData && (
            <div className={styles.daemonMeta}>
              <span className="mono">
                {t.logs.daemonPathLabel}: {daemonData.log_path}
                {daemonData.truncated ? ` (${t.logs.daemonTruncatedNote})` : ""}
              </span>
              <span className="mono">
                {debouncedDaemonQuery.trim()
                  ? fmt(t.logs.daemonMatchedLabel, {
                      shown: daemonData.lines.length,
                      matched: daemonData.matched_lines ?? daemonData.lines.length,
                      total: daemonData.total_lines,
                    })
                  : fmt(t.logs.daemonLinesLabel, { shown: daemonData.lines.length, total: daemonData.total_lines })}
              </span>
            </div>
          )}
          <div className={`${styles.panel} ${styles.daemonViewport}`}>
            {groupedDaemonRows.length === 0 ? (
              <div className={styles.empty}>{t.logs.emptyDaemon}</div>
            ) : (
              groupedDaemonRows.map((group, index) => {
                const { entry, count, firstTs, lastTs, rawLines } = group;
                const copyId = `daemon-${index}`;
                return (
                  <div key={`${index}-${entry.tsLabel}`} className={styles.daemonRow}>
                    <span className={`${styles.daemonTimestamp} mono`}>{entry.tsLabel}</span>
                    <span className={`${styles.pill} ${entry.level === "ERROR" ? styles.pillDanger : ""}`}>{entry.level}</span>
                    <div className={styles.daemonBody}>
                      <span className={styles.daemonMessage}>{entry.message}</span>
                      {entry.fields.length > 0 && (
                        <div className={`${styles.daemonFields} mono`}>
                          {entry.fields.map((field, fieldIndex) => (
                            <span key={`${field.key}-${fieldIndex}`} className={field.key === "error" ? styles.daemonFieldError : ""}>
                              {field.key}={field.value}
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                    <div className={styles.daemonRight}>
                      {count > 1 && (
                        <span title={fmt(t.logs.daemonRepeatTooltip, {
                          count,
                          from: daemonNewestFirst ? lastTs : firstTs,
                          to: daemonNewestFirst ? firstTs : lastTs,
                        })}>
                          ×{count}
                        </span>
                      )}
                      <button type="button" className={styles.daemonCopy} title={t.logs.daemonCopyLine} onClick={() => void handleCopy(copyId, rawLines.join("\n"))}>
                        {copiedKey === copyId ? <Check size={12} /> : <Copy size={12} />}
                      </button>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </>
      )}
    </div>
  );
}
