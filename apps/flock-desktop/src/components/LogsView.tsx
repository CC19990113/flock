import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  Check,
  Copy,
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

interface LogsViewProps {
  online: boolean;
  commandLogs: CommandLogsResponse | null;
  onCommandLogsChange: (next: CommandLogsResponse) => void;
}

type LogsSubTab = "commands" | "daemon";
type CommandFilterKind = "all" | "cli" | "hook" | "worker" | "ok" | "failed";

function formatLogTime(tsMs: number): string {
  if (!tsMs) return "—";
  const d = new Date(tsMs);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  const ms = String(d.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${ms}`;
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

function previewLine(entry: CommandLogEntry): string {
  const raw = (entry.error || entry.output || "").trim();
  if (!raw) return "";
  const firstLine = raw.split(/\r?\n/)[0] ?? "";
  return firstLine.length > 140 ? `${firstLine.slice(0, 140)}…` : firstLine;
}

function daemonLineClass(line: string): string {
  if (/\bERROR\b/.test(line)) return "daemon-line error";
  if (/\bWARN\b/.test(line)) return "daemon-line warn";
  return "daemon-line";
}

export const LogsView: React.FC<LogsViewProps> = ({
  online,
  commandLogs,
  onCommandLogsChange,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [subTab, setSubTab] = useState<LogsSubTab>("commands");
  const [filterKind, setFilterKind] = useState<CommandFilterKind>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string>("");
  const [loadingCommands, setLoadingCommands] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const [daemonData, setDaemonData] = useState<DaemonLogsResponse | null>(null);
  const [daemonLines, setDaemonLines] = useState<number>(300);
  const [daemonQuery, setDaemonQuery] = useState("");
  const [loadingDaemon, setLoadingDaemon] = useState(false);

  const refreshCommands = useCallback(async () => {
    if (!online) return;
    setLoadingCommands(true);
    try {
      const res = await api.getCommandLogs({ limit: 300 });
      onCommandLogsChange(res);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setLoadingCommands(false);
    }
  }, [online, onCommandLogsChange]);

  const refreshDaemon = useCallback(
    async (lines = daemonLines, q = daemonQuery) => {
      if (!online) return;
      setLoadingDaemon(true);
      try {
        const res = await api.getDaemonLogs({
          lines,
          query: q.trim() || undefined,
        });
        setDaemonData(res);
      } catch (err) {
        toast.error(err instanceof Error ? err.message : String(err));
      } finally {
        setLoadingDaemon(false);
      }
    },
    [online, daemonLines, daemonQuery]
  );

  useEffect(() => {
    if (!online) return;
    if (subTab === "commands") {
      void refreshCommands();
    } else {
      void refreshDaemon();
    }
  }, [online, subTab, refreshCommands, refreshDaemon]);

  const filteredEntries = useMemo(() => {
    const entries = commandLogs?.entries ?? [];
    const needle = searchQuery.trim().toLowerCase();
    return entries.filter((e) => {
      if (filterKind === "cli" && e.source !== "cli" && e.source !== "daemon") {
        return false;
      }
      if (filterKind === "hook" && e.source !== "hook") return false;
      if (filterKind === "worker" && !e.source.startsWith("worker:")) return false;
      if (filterKind === "ok" && !e.ok) return false;
      if (filterKind === "failed" && e.ok) return false;
      if (!needle) return true;
      return (
        e.command_line.toLowerCase().includes(needle) ||
        e.command.toLowerCase().includes(needle) ||
        e.output.toLowerCase().includes(needle) ||
        (e.error ?? "").toLowerCase().includes(needle) ||
        (e.cwd ?? "").toLowerCase().includes(needle) ||
        e.source.toLowerCase().includes(needle)
      );
    });
  }, [commandLogs, filterKind, searchQuery]);

  useEffect(() => {
    if (filteredEntries.length === 0) {
      if (selectedId) setSelectedId("");
      return;
    }
    if (!filteredEntries.some((e) => e.id === selectedId)) {
      setSelectedId(filteredEntries[0].id);
    }
  }, [filteredEntries, selectedId]);

  const selectedEntry = useMemo(
    () => filteredEntries.find((e) => e.id === selectedId) ?? filteredEntries[0] ?? null,
    [filteredEntries, selectedId]
  );

  const handleClearLogs = async () => {
    try {
      await api.clearCommandLogs();
      setConfirmClear(false);
      setSelectedId("");
      toast.info(t.logs.clearedToast);
      await refreshCommands();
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

        {subTab === "commands" && commandLogs && (
          <div className="logs-retention-meta">
            <span className="pill green">
              <span className="dot green" />
              {t.logs.liveBadge}
            </span>
            <span className="mono muted">
              {fmt(t.logs.retentionSummary, {
                count: commandLogs.total_count,
                size: formatBytes(commandLogs.db_bytes),
                days: commandLogs.retention_days,
                cliMax: commandLogs.max_cli_entries,
                hookMax: commandLogs.max_hook_entries,
              })}
            </span>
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
                onClick={() => void refreshCommands()}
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
              {filteredEntries.length === 0 ? (
                <div className="logs-empty muted">{t.logs.emptyCommands}</div>
              ) : (
                filteredEntries.map((entry) => {
                  const preview = previewLine(entry);
                  const active = selectedEntry?.id === entry.id;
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
                        <span className="pill">{entry.source}</span>
                        <span className="mono logs-row-time">
                          {formatLogTime(entry.timestamp_ms)}
                        </span>
                        <span className="mono logs-row-dur">{entry.duration_ms}ms</span>
                      </div>
                      <div className="mono logs-row-cmd">$ {entry.command_line}</div>
                      {preview && <div className="mono logs-row-preview">{preview}</div>}
                    </button>
                  );
                })
              )}
            </div>

            <div className="logs-detail">
              {!selectedEntry ? (
                <div className="logs-empty muted">{t.logs.selectHint}</div>
              ) : (
                <div className="logs-detail-inner">
                  <div className="logs-detail-head">
                    <div className="logs-detail-cmd mono">$ {selectedEntry.command_line}</div>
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

            <div className="logs-filter-pills">
              {[200, 500, 1000].map((n) => (
                <button
                  key={n}
                  type="button"
                  className={`filter-pill ${daemonLines === n ? "active" : ""}`}
                  onClick={() => {
                    setDaemonLines(n);
                    void refreshDaemon(n, daemonQuery);
                  }}
                >
                  {n}
                </button>
              ))}
            </div>

            <div className="logs-toolbar-actions">
              <button
                type="button"
                className="btn ghost sm"
                disabled={!online || loadingDaemon}
                onClick={() => void refreshDaemon(daemonLines, daemonQuery)}
              >
                <RefreshCw size={13} className={loadingDaemon ? "spin" : ""} />
                {t.logs.refresh}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={!daemonData || daemonData.lines.length === 0}
                onClick={() =>
                  void handleCopy("daemon", daemonData?.lines.join("\n") ?? "")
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
              </span>
              <span>
                {fmt(t.logs.daemonLinesLabel, {
                  shown: daemonData.lines.length,
                  total: daemonData.total_lines,
                })}
              </span>
            </div>
          )}

          <div className="daemon-log-viewer mono">
            {!daemonData || daemonData.lines.length === 0 ? (
              <div className="logs-empty muted">{t.logs.emptyDaemon}</div>
            ) : (
              daemonData.lines.map((line, idx) => (
                <div key={idx} className={daemonLineClass(line)}>
                  {line}
                </div>
              ))
            )}
          </div>
        </>
      )}
    </div>
  );
};
