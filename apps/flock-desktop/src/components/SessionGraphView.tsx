import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  Copy,
  Database,
  FolderGit2,
  History,
  RefreshCw,
  Search,
  SlidersHorizontal,
  X,
} from "lucide-react";
import { api, formatBytes, formatDateTime } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { SelectDropdown, type DropdownOption } from "./Dropdown";
import type {
  RemoteHubSummary,
  SessionGraphHit,
  SessionGraphIndexResponse,
  SessionGraphSearchResponse,
  SessionGraphSource,
  SessionGraphStatusResponse,
  SessionGraphTimelineResponse,
  SessionGraphWorkspaceStat,
  SessionGraphWorkspacesResponse,
} from "../types";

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
  const [sourceFilter, setSourceFilter] = useState<string>("");
  const [nodeFilter, setNodeFilter] = useState<string>("local");
  const [workspaceFilter, setWorkspaceFilter] = useState("");

  const [status, setStatus] = useState<SessionGraphStatusResponse | null>(null);
  const [workspaces, setWorkspaces] = useState<SessionGraphWorkspaceStat[]>([]);
  const [hits, setHits] = useState<SessionGraphHit[] | null>(null);
  const [totalHits, setTotalHits] = useState(0);
  const [truncated, setTruncated] = useState(false);
  const [lastQueryLabel, setLastQueryLabel] = useState("");

  const [searching, setSearching] = useState(false);
  const [reindexing, setReindexing] = useState(false);
  const [reindexNotice, setReindexNotice] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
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
    async (overrideQuery?: string) => {
      const activeQ = (overrideQuery ?? query).trim();
      const activeSource = sourceFilter.trim() || undefined;
      const activeNode = nodeFilter.trim() || undefined;
      const activeWorkspace = workspaceFilter.trim() || undefined;

      setSearching(true);
      setErrorMsg(null);
      try {
        if (activeQ.length > 0) {
          const res = await api.querySessionGraph<SessionGraphSearchResponse>({
            operation: "search",
            query: activeQ,
            source: activeSource,
            node: activeNode,
            workspace: activeWorkspace,
            limit: 40,
            dedupe_by_session: true,
          });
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
          setHits(mapped);
          setTotalHits(mapped.length);
          setTruncated(Boolean(res?.truncated));
          setLastQueryLabel(activeSource || activeWorkspace || "*");
        }
      } catch (err) {
        setErrorMsg(err instanceof Error ? err.message : String(err));
        setHits([]);
        setTotalHits(0);
        setTruncated(false);
      } finally {
        setSearching(false);
      }
    },
    [query, sourceFilter, nodeFilter, workspaceFilter]
  );

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void runSearch();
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
      if (hits !== null) {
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
            <Database size={14} />
            {status?.indexed ? (
              <span>
                {fmt(t.sessiongraph.statsIndexed, {
                  sessions: status.sessions,
                  entries: status.entries,
                  workspaces: status.workspaces,
                  size: formatBytes(status.bytes),
                })}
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

          {hits !== null && (
            <button
              type="button"
              className="btn"
              onClick={() => {
                setQuery("");
                setSourceFilter("");
                setWorkspaceFilter("");
                setHits(null);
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
      {hits === null ? (
        <section className="card">
          <div className="empty-state">
            <History size={26} />
            <div style={{ fontWeight: 650, color: "var(--text-primary)" }}>
              {t.sessiongraph.emptyPromptTitle}
            </div>
            <div style={{ maxWidth: 480 }}>{t.sessiongraph.emptyPromptDesc}</div>
          </div>
        </section>
      ) : (
        <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
            }}
          >
            <span style={{ fontWeight: 650 }}>
              {fmt(t.sessiongraph.resultsHeading, {
                count: hits.length,
                total: totalHits,
              })}
            </span>
            {truncated && (
              <span className="pill slate">{t.sessiongraph.truncatedNote}</span>
            )}
          </div>

          {hits.length === 0 ? (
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
                        <span>{hit.sessionId}</span>
                        {isCopied && <span>· {t.sessiongraph.copiedBadge}</span>}
                      </button>
                    </div>

                    <div className="sg-hit-snippet">
                      {renderHighlightedSnippet(hit.snippet)}
                    </div>

                    {hit.workspace && (
                      <div className="sg-hit-workspace mono" title={hit.workspace}>
                        <FolderGit2 size={12} style={{ flexShrink: 0 }} />
                        <span>{hit.workspace}</span>
                      </div>
                    )}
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
