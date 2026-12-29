import React from "react";
import { AlertTriangle, Brain, ExternalLink, Info, RefreshCw } from "lucide-react";
import { formatBytes, formatDateTime } from "../../api";
import { countValue } from "../../formatCounts";
import { fmt } from "../../i18n";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { usePreferences } from "../../PreferencesContext";
import { UiTooltip } from "../ui/Tooltip";
import type {
  SessionGraphRecallCard,
  SessionGraphSourceStat,
  SessionGraphStatusResponse,
  SessionGraphRemoteError,
  SessionGraphWarnings,
} from "../../types";
import { feedKey } from "../../features/sessiongraph/query/model/feed";
import { parseDigestSegments, SOURCE_COLOR_VAR, SOURCE_TONE } from "./memoryUtils";

interface MemoryWarningsProps {
  warnings?: SessionGraphWarnings;
  busy: boolean;
  onRetryNode: (error: SessionGraphRemoteError) => void;
}

export function MemoryWarnings({ warnings, busy, onRetryNode }: MemoryWarningsProps) {
  const { t } = usePreferences();
  const reason = warnings?.degradedReason ?? warnings?.degraded_reason;
  return (
    <>
      {(warnings?.degraded || reason) && (
        <div className="pill amber" role="status">
          {reason || t.sessiongraph.degradedBadge}
        </div>
      )}
      {warnings?.unavailableNodes?.map(node => (
        <div className="gm-remote-warn" role="status" key={node.hubId}>
          {node.displayName || node.hubId} · {node.reason}
        </div>
      ))}
      {warnings?.remoteErrors?.map(error => (
        <div className="gm-remote-warn" role="alert" key={error.hubId}>
          <span>
            {error.displayName || error.hubId}: {error.error}
            {typeof error.status === "number" && ` · ${error.status}`}
            {typeof error.code === "string" && ` · ${error.code}`}
          </span>
          <button
            type="button"
            className="btn btn-sm"
            aria-label={`${t.app.retry} ${error.displayName || error.hubId}`}
            title={`${t.app.retry} ${error.displayName || error.hubId}`}
            disabled={busy || error.retryable === false || !error.hubId.trim() || /^all$/i.test(error.hubId.trim())}
            onClick={() => onRetryNode(error)}
          >
            {t.app.retry}
          </button>
        </div>
      ))}
    </>
  );
}

interface MemoryDashboardProps extends MemoryWarningsProps {
  online: boolean;
  errorMsg?: string | null;
  onRetry: () => void;
  status: SessionGraphStatusResponse | null;
  sourceStats: SessionGraphSourceStat[];
  totalSourceSessions: number;
  sourceFilter: string;
  recentErrors: SessionGraphRecallCard[];
  recentErrorsLoading: boolean;
  onSourceChange: (src: string) => void;
  onSelectErrorCard: (card: SessionGraphRecallCard) => void;
  sourceLabel: (src: string) => string;
}

export const MemoryDashboard: React.FC<MemoryDashboardProps> = ({
  online,
  errorMsg,
  warnings,
  busy,
  onRetryNode,
  onRetry,
  status,
  sourceStats,
  totalSourceSessions,
  sourceFilter,
  recentErrors,
  recentErrorsLoading,
  onSourceChange,
  onSelectErrorCard,
  sourceLabel,
}) => {
  const { t, resolvedLocale } = usePreferences();

  if (!online) {
    return <div className="gm-dashboard" role="status">{(resolvedLocale === "zh-CN" ? "离线" : "Offline")}</div>;
  }

  return (
    <div className="gm-dashboard">
      {errorMsg && (
        <div className="gm-remote-warn" role="alert">
          <AlertTriangle size={18} /> {errorMsg}
          <button type="button" className="btn btn-sm" disabled={busy} onClick={onRetry}>{t.app.retry}</button>
        </div>
      )}
      <MemoryWarnings warnings={warnings} busy={busy} onRetryNode={onRetryNode} />
      <div className="gm-dash-hero">
        <div className="gm-inspector-emblem">
          <Brain size={22} />
        </div>
        <div className="gm-dash-hero-copy">
          <div className="gm-dash-title" style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <span>{t.sessiongraph.inspectorEmptyTitle}</span>
            <span className="gm-version-pill mono">
              {resolvedLocale === "zh-CN" ? "SessionGraph v7 · 10 源" : "SessionGraph v7 · 10 sources"}
            </span>
          </div>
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
                {countValue(status.sessions)?.toLocaleString(resolvedLocale) ?? "—"}
              </span>
            </div>
            <div className="gm-kpi-card accent">
              <span className="gm-kpi-label">{t.sessiongraph.metricDigests}</span>
              <span className="gm-kpi-val mono">
                {countValue(status.digests ?? 0)?.toLocaleString(resolvedLocale) ?? "—"}
              </span>
            </div>
            <div className="gm-kpi-card">
              <span className="gm-kpi-label">{t.sessiongraph.metricWorkspaces}</span>
              <span className="gm-kpi-val mono">
                {countValue(status.workspaces)?.toLocaleString(resolvedLocale) ?? "—"}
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
                {!!status.indexedAt && (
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
                      aria-pressed={active}
                      onClick={() => onSourceChange(active ? "" : st.source)}
                    >
                      <span className="gm-dist-name">
                        <span className="gm-source-dot" style={{ background: color }} />
                        <span title={sourceLabel(st.source)}>{sourceLabel(st.source)}</span>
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

          {/* Compact Recent Error Memories */}
          {(recentErrorsLoading || recentErrors.length > 0) && (
            <div className="gm-err-widget">
              <div className="gm-section-head">
                <span className="gm-section-label gm-err-label">
                  <AlertTriangle size={12} />
                  {t.sessiongraph.recentErrorsTitle}
                </span>
                <span className="gm-dash-sync">{t.sessiongraph.recentErrorsHint}</span>
              </div>

              {recentErrorsLoading && recentErrors.length === 0 ? (
                <div className="gm-err-loading" role="status">
                  <RefreshCw size={12} className="spin" />
                  <span>{t.sessiongraph.searching}</span>
                </div>
              ) : (
                <div className="gm-err-list">
                  {recentErrors.slice(0, 4).map((card) => {
                    const errSeg = parseDigestSegments(card.digest).find(
                      (s) => s.kind === "error"
                    );
                    const preview =
                      errSeg?.text ||
                      (typeof card.digest === "string" && card.digest.slice(0, 120)) ||
                      card.title ||
                      t.sessiongraph.untitledSession;
                    return (
                      <button
                        key={feedKey(card)}
                        data-memory-row={`dashboard:${feedKey(card)}`}
                        type="button"
                        className="gm-err-item"
                        onClick={() => onSelectErrorCard(card)}
                      >
                        <div className="gm-err-item-head">
                          <span className={`pill ${SOURCE_TONE[card.source] ?? "slate"}`}>
                            {sourceLabel(card.source)}
                          </span>
                          <span className="gm-err-item-title">
                            {card.title || t.sessiongraph.untitledSession}
                          </span>
                          <span className="gm-card-time mono">
                            {formatDateTime(card.time, resolvedLocale)}
                          </span>
                        </div>
                        <div className="gm-err-item-preview mono">{preview}</div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </>
      )}

      {/* L1–L4 Progressive Disclosure Ladder (aligned with apps/flock-docs) */}
      <div className="gm-tier-stack">
        <div className="gm-tier-item">
          <div className="gm-tier-badge t1 mono">L1</div>
          <div className="gm-tier-copy">
            <div className="gm-tier-title gm-tier-title-row">
              <span>{t.sessiongraph.inspectorLayer1Title}</span>
              <UiTooltip content={t.sessiongraph.engineTooltip}>
                <span className="gm-info-dot" aria-label={t.sessiongraph.engineTooltip}>
                  <Info size={11} />
                </span>
              </UiTooltip>
            </div>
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
        <div className="gm-tier-item">
          <div className="gm-tier-badge t4 mono">L4</div>
          <div className="gm-tier-copy">
            <div className="gm-tier-title">
              {resolvedLocale === "zh-CN" ? "原文事件证据 (event)" : "Raw event evidence (event)"}
            </div>
            <div className="gm-tier-desc">
              {resolvedLocale === "zh-CN"
                ? "按精确 seq 按需拉取单条原始事件，避免整段历史塞爆上下文。"
                : "Fetch one exact raw event by seq on demand without bloating context."}
            </div>
          </div>
        </div>
      </div>

      <div className="gm-dash-footer">
        <span className="mono">{t.sessiongraph.keyboardHint}</span>
        <div className="gm-quick-pills">
          <a
            className="gm-docs-link"
            href={resolvedLocale === "zh-CN"
              ? "https://cc19990113.github.io/flock/docs/memory/memory-v2-vault/"
              : "https://cc19990113.github.io/flock/docs/en/memory/memory-v2-vault/"}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <ExternalLink size={11} aria-hidden="true" />
            <span>{resolvedLocale === "zh-CN" ? "记忆库 v2 文档" : "Memory v2 Docs"}</span>
          </a>
          <a
            className="gm-docs-link"
            href={resolvedLocale === "zh-CN"
              ? "https://cc19990113.github.io/flock/docs/memory/sessiongraph-v7/"
              : "https://cc19990113.github.io/flock/docs/en/memory/sessiongraph-v7/"}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <ExternalLink size={11} aria-hidden="true" />
            <span>{resolvedLocale === "zh-CN" ? "SessionGraph v7 文档" : "SessionGraph v7 Docs"}</span>
          </a>
        </div>
      </div>
    </div>
  );
};
