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
} from "lucide-react";
import { toast } from "sonner";
import { api, formatBytes } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  CommandLogEntry,
  CommandLogsResponse,
  DaemonLogsResponse,
} from "../types";

// The legacy LogsView remains the old-entry implementation until 02c switches
// the operations route. L1.V exposes the new page without changing that entry.
export { LogsPage } from "../features/logs";
export type { LogsDataSource, LogsPageProps } from "../features/logs";

interface LogsViewProps {
  online: boolean;
  liveEntry: CommandLogEntry | null;
  clearSignal: number;
}

type LogsSubTab = "commands" | "daemon";
type CommandFilterKind = "all" | "cli" | "mcp" | "hook" | "worker" | "ok" | "failed";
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
        // Capture free-text error message through end of line cleanly.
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

function stripOuterQuotes(v: string): string {
  if (v.length >= 2 && v.startsWith('"') && v.endsWith('"')) {
    return v.slice(1, -1);
  }
  return v;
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

function sourcePillClass(source: string): string {
  if (isMcpSource(source)) return "source-mcp";
  if (source === "cli" || source === "daemon") return "source-cli";
  if (source.startsWith("worker:")) return "source-worker";
  if (source === "hook") return "source-hook";
  return "";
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
  if (kind === "cli" || kind === "mcp" || kind === "hook" || kind === "worker") {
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
  const [commandLogs, setCommandLogs] = useState<CommandLogsResponse | null>(null);
  const [selectedId, setSelectedId] = useState<string>("");
  const [loadingCommands, setLoadingCommands] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const [daemonData, setDaemonData] = useState<DaemonLogsResponse | null>(null);
  const [daemonLines, setDaemonLines] = useState<number>(200);
  const [daemonQuery, setDaemonQuery] = useState("");
  const [debouncedDaemonQuery, setDebouncedDaemonQuery] = useState("");
  const [daemonLevelFilter, setDaemonLevelFilter] = useState<DaemonLevelFilter>("ALL");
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
      const nextTotal = alreadyPresent ? prev.total_count : prev.total_count + 1;
      const { filterKind: curKind, debouncedQuery: curQuery } = activeFilterRef.current;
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
  }, [parsedDaemonLines, daemonNewestFirst, daemonLevelFilter, collapseRepeats]);

  useEffect(() => {
    const el = daemonViewerRef.current;
    if (!el || !daemonData) return;
    if (daemonNewestFirst) {
      el.scrollTop = 0;
    } else {
      el.scrollTop = el.scrollHeight;
    }
  }, [daemonNewestFirst, daemonData]);

  const handleClearLogs = async () => {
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
    <div className="logs-view">
      <div className="logs-header-bar">
        <div className="logs-subtabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "commands"}
            className={`logs-subtab-btn ${subTab === "commands" ? "active" : ""}`}
            onClick={() => setSubTab("commands")}
          >
            <Terminal size={13} />
            {t.logs.tabCommands}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "daemon"}
            className={`logs-subtab-btn ${subTab === "daemon" ? "active" : ""}`}
            onClick={() => setSubTab("daemon")}
          >
            {t.logs.tabDaemon}
          </button>
        </div>

        {subTab === "commands" && (
          <div className="logs-retention-meta">
            <span className={`pill ${online ? "green" : ""}`}>
              <span className={`dot ${online ? "green" : ""}`} />
              {online ? t.logs.liveBadge : t.logs.offlineBadge}
            </span>
            {commandLogs && (
              <span className="mono muted">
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
      </div>

      {subTab === "commands" ? (
        <>
          <div className="logs-toolbar">
            <div className="logs-search-wrap">
              <Search size={14} />
              <input
                type="text"
                className="input logs-search-input"
                placeholder={t.logs.searchPlaceholder}
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
              />
            </div>

            <div className="logs-filter-pills">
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
              ).map(([kind, label]) => (
                <button
                  key={kind}
                  type="button"
                  className={`filter-pill ${filterKind === kind ? "active" : ""}`}
                  onClick={() => setFilterKind(kind)}
                >
                  {label}
                </button>
              ))}
            </div>

            <div className="logs-toolbar-actions">
              <button
                type="button"
                className="btn ghost sm"
                disabled={!online || loadingCommands}
                onClick={() => void fetchCommands(filterKind, debouncedQuery)}
              >
                <RefreshCw size={13} className={loadingCommands ? "spin" : ""} />
                {t.logs.refresh}
              </button>

              {confirmClear ? (
                <div className="logs-clear-confirm">
                  <span className="muted" style={{ fontSize: "var(--text-xs)" }}>
                    {t.logs.confirmClearPrompt}
                  </span>
                  <button
                    type="button"
                    className="btn danger sm"
                    onClick={() => void handleClearLogs()}
                  >
                    {t.logs.confirmClearYes}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => setConfirmClear(false)}
                  >
                    {t.logs.cancel}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={!online || (commandLogs?.total_count ?? 0) === 0}
                  onClick={() => setConfirmClear(true)}
                >
                  <Trash2 size={13} />
                  {t.logs.clearLogs}
                </button>
              )}
            </div>
          </div>

          <div className="logs-split">
            <div className="logs-list">
              {entries.length === 0 ? (
                <div className="logs-empty muted">{t.logs.emptyCommands}</div>
              ) : (
                <>
                  {entries.map((entry) => {
                    const preview = previewLine(entry);
                    const active = selectedEntry?.id === entry.id;
                    const mcp = isMcpSource(entry.source);
                    return (
                      <button
                        key={entry.id}
                        type="button"
                        className={`logs-row ${active ? "active" : ""} ${entry.ok ? "" : "failed"}`}
                        onClick={() => setSelectedId(entry.id)}
                      >
                        <div className="logs-row-top">
                          <span className={`pill ${entry.ok ? "green" : "red"}`}>
                            {entry.ok ? `OK ${entry.exit_code}` : `ERR ${entry.exit_code}`}
                          </span>
                          <span className={`pill ${sourcePillClass(entry.source)}`}>
                            {entry.source}
                          </span>
                          <span className="mono logs-row-time">
                            {formatLogTime(entry.timestamp_ms)}
                          </span>
                          <span className="mono logs-row-dur">{entry.duration_ms}ms</span>
                        </div>
                        <div className="mono logs-row-cmd">
                          {mcp ? entry.command_line : `$ ${entry.command_line}`}
                        </div>
                        {preview && <div className="mono logs-row-preview">{preview}</div>}
                      </button>
                    );
                  })}
                  {commandLogs?.has_more && (
                    <div className="logs-load-more">
                      <button
                        type="button"
                        className="btn ghost sm"
                        disabled={!online || loadingMore}
                        onClick={handleLoadMore}
                      >
                        {loadingMore
                          ? t.logs.loadingMore
                          : fmt(t.logs.loadMore, {
                              shown: entries.length,
                              total: filteredTotal,
                            })}
                      </button>
                    </div>
                  )}
                </>
              )}
            </div>

            <div className="logs-detail">
              {!selectedEntry ? (
                <div className="logs-empty muted">{t.logs.selectHint}</div>
              ) : (
                <div className="logs-detail-inner">
                  <div className="logs-detail-head">
                    <div className="logs-detail-cmd mono">
                      {isMcpSource(selectedEntry.source)
                        ? selectedEntry.command_line
                        : `$ ${selectedEntry.command_line}`}
                    </div>
                    <div className="logs-detail-actions">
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
                        onClick={() =>
                          void handleCopy(
                            "out",
                            selectedEntry.error
                              ? `${selectedEntry.output}\n\n[ERROR]\n${selectedEntry.error}`.trim()
                              : selectedEntry.output
                          )
                        }
                      >
                        {copiedKey === "out" ? <Check size={12} /> : <Copy size={12} />}
                        {copiedKey === "out" ? t.logs.copied : t.logs.copyOutput}
                      </button>
                    </div>
                  </div>

                  <div className="logs-meta-grid">
                    <div className="logs-meta-item">
                      <span className="logs-meta-label">{t.logs.labelTime}</span>
                      <span className="mono">
                        {formatFullDateTime(selectedEntry.timestamp_ms, resolvedLocale)}
                      </span>
                    </div>
                    <div className="logs-meta-item">
                      <span className="logs-meta-label">{t.logs.labelSource}</span>
                      <span className="mono">{selectedEntry.source}</span>
                    </div>
                    <div className="logs-meta-item">
                      <span className="logs-meta-label">{t.logs.labelExitCode}</span>
                      <span className={`mono ${selectedEntry.ok ? "" : "text-red"}`}>
                        {selectedEntry.exit_code}
                      </span>
                    </div>
                    <div className="logs-meta-item">
                      <span className="logs-meta-label">{t.logs.labelDuration}</span>
                      <span className="mono">{selectedEntry.duration_ms} ms</span>
                    </div>
                    <div className="logs-meta-item">
                      <span className="logs-meta-label">{t.logs.labelPid}</span>
                      <span className="mono">{selectedEntry.pid}</span>
                    </div>
                    <div className="logs-meta-item logs-meta-cwd">
                      <span className="logs-meta-label">{t.logs.labelCwd}</span>
                      <span className="mono">{selectedEntry.cwd || "—"}</span>
                    </div>
                  </div>

                  {selectedToolArgs && (
                    <div className="logs-block">
                      <div className="logs-block-title">{t.logs.labelArguments}</div>
                      <pre className="logs-pre mono">{selectedToolArgs}</pre>
                    </div>
                  )}

                  {selectedEntry.error && (
                    <div className="logs-block error">
                      <div className="logs-block-title">{t.logs.labelError}</div>
                      <pre className="logs-pre mono">{selectedEntry.error}</pre>
                    </div>
                  )}

                  <div className="logs-block">
                    <div className="logs-block-title">{t.logs.labelOutput}</div>
                    <pre className="logs-pre mono">
                      {selectedEntry.output || t.logs.noOutput}
                    </pre>
                  </div>
                </div>
              )}
            </div>
          </div>
        </>
      ) : (
        <>
          <div className="logs-toolbar">
            <div className="logs-search-wrap">
              <Search size={14} />
              <input
                type="text"
                className="input logs-search-input"
                placeholder={t.logs.daemonSearchPlaceholder}
                value={daemonQuery}
                onChange={(e) => setDaemonQuery(e.target.value)}
              />
            </div>

            <div className="daemon-level-pills">
              {(
                [
                  ["ALL", t.logs.daemonLevelAll, daemonLevelCounts.ALL],
                  ["INFO", "INFO", daemonLevelCounts.INFO],
                  ["WARN", "WARN", daemonLevelCounts.WARN],
                  ["ERROR", "ERROR", daemonLevelCounts.ERROR],
                ] as Array<[DaemonLevelFilter, string, number]>
              ).map(([lvl, label, cnt]) => (
                <button
                  key={lvl}
                  type="button"
                  className={`filter-pill ${daemonLevelFilter === lvl ? "active" : ""}`}
                  onClick={() => setDaemonLevelFilter(lvl)}
                >
                  {label}
                  {cnt > 0 ? ` ${cnt}` : ""}
                </button>
              ))}
            </div>

            <div className="logs-filter-pills">
              {[200, 500, 1000].map((n) => (
                <button
                  key={n}
                  type="button"
                  className={`filter-pill ${daemonLines === n ? "active" : ""}`}
                  onClick={() => setDaemonLines(n)}
                >
                  {n}
                </button>
              ))}
            </div>

            <div className="logs-toolbar-actions">
              <button
                type="button"
                className={`btn ghost sm ${collapseRepeats ? "active" : ""}`}
                aria-pressed={collapseRepeats}
                onClick={() => setCollapseRepeats((v) => !v)}
              >
                <Layers size={13} />
                {t.logs.daemonCollapseDupes}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => setDaemonNewestFirst((v) => !v)}
              >
                <ArrowDownUp size={13} />
                {daemonNewestFirst
                  ? t.logs.daemonNewestFirst
                  : t.logs.daemonOldestFirst}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={!online || loadingDaemon}
                onClick={() => void fetchDaemon(daemonLines, debouncedDaemonQuery)}
              >
                <RefreshCw size={13} className={loadingDaemon ? "spin" : ""} />
                {t.logs.refresh}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={groupedDaemonRows.length === 0}
                onClick={() =>
                  void handleCopy(
                    "daemon",
                    groupedDaemonRows.flatMap((g) => g.rawLines).join("\n")
                  )
                }
              >
                {copiedKey === "daemon" ? <Check size={12} /> : <Copy size={12} />}
                {copiedKey === "daemon" ? t.logs.copied : t.logs.copyAll}
              </button>
            </div>
          </div>

          {daemonData && (
            <div className="logs-daemon-meta mono muted">
              <span>
                {t.logs.daemonPathLabel}: {daemonData.log_path}
                {daemonData.truncated ? ` (${t.logs.daemonTruncatedNote})` : ""}
              </span>
              <span>
                {debouncedDaemonQuery.trim()
                  ? fmt(t.logs.daemonMatchedLabel, {
                      shown: daemonData.lines.length,
                      matched: daemonData.matched_lines ?? daemonData.lines.length,
                      total: daemonData.total_lines,
                    })
                  : fmt(t.logs.daemonLinesLabel, {
                      shown: daemonData.lines.length,
                      total: daemonData.total_lines,
                    })}
              </span>
            </div>
          )}

          <div ref={daemonViewerRef} className="daemon-log-viewer">
            {groupedDaemonRows.length === 0 ? (
              <div className="logs-empty muted">{t.logs.emptyDaemon}</div>
            ) : (
              groupedDaemonRows.map((group, idx) => {
                const { entry, count, firstTs, lastTs, rawLines } = group;
                const levelClass = `level-${entry.level.toLowerCase()}`;
                const badgeClass = entry.level.toLowerCase();
                const copyId = `dline-${idx}`;
                return (
                  <div key={`${idx}-${entry.tsLabel}`} className={`daemon-row ${levelClass}`}>
                    <span className="daemon-row-ts mono">{entry.tsLabel}</span>
                    <span className={`daemon-level-badge ${badgeClass}`}>
                      {entry.level}
                    </span>
                    <div className="daemon-row-body">
                      <span className="daemon-row-msg">{entry.message}</span>
                      {entry.fields.length > 0 && (
                        <div className="daemon-kv-list mono">
                          {entry.fields.map((f, fIdx) => (
                            <span
                              key={`${f.key}-${fIdx}`}
                              className={`daemon-kv ${f.key === "error" ? "is-error" : ""}`}
                            >
                              <span className="daemon-kv-key">{f.key}=</span>
                              <span className="daemon-kv-val">{f.value}</span>
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                    <div className="daemon-row-right">
                      {count > 1 && (
                        <span
                          className="daemon-repeat-badge"
                          title={fmt(t.logs.daemonRepeatTooltip, {
                            count,
                            from: daemonNewestFirst ? lastTs : firstTs,
                            to: daemonNewestFirst ? firstTs : lastTs,
                          })}
                        >
                          ×{count}
                        </span>
                      )}
                      <button
                        type="button"
                        className={`daemon-row-copy ${copiedKey === copyId ? "copied" : ""}`}
                        title={t.logs.daemonCopyLine}
                        onClick={() => void handleCopy(copyId, rawLines.join("\n"))}
                      >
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
};
