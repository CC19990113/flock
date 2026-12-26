import React from "react";
import { AlertTriangle, Brain, Info, RefreshCw } from "lucide-react";
import { formatBytes, formatDateTime } from "../../api";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { UiTooltip } from "../ui/Tooltip";
import type {
  SessionGraphRecallCard,
  SessionGraphSourceStat,
  SessionGraphStatusResponse,
} from "../../types";
import { parseDigestSegments, SOURCE_COLOR_VAR, SOURCE_TONE } from "./memoryUtils";

interface MemoryDashboardProps {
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

  return (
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
                      onClick={() => onSourceChange(active ? "" : st.source)}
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
                <div className="gm-err-loading">
                  <RefreshCw size={12} className="spin" />
                  <span>{t.sessiongraph.searching}</span>
                </div>
              ) : (
                <div className="gm-err-list">
                  {recentErrors.slice(0, 4).map((card, idx) => {
                    const errSeg = parseDigestSegments(card.digest).find(
                      (s) => s.kind === "error"
                    );
                    const preview =
                      errSeg?.text ||
                      card.digest.slice(0, 120) ||
                      card.title ||
                      t.sessiongraph.untitledSession;
                    return (
                      <button
                        key={`err:${card.source}:${card.sessionId}:${card.startSeq}:${idx}`}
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

      {/* De-jargoned 3-Step Overview (technical engine details in tooltip) */}
      <div className="gm-tier-stack">
        <div className="gm-tier-item">
          <div className="gm-tier-badge t1 mono">1</div>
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
          <div className="gm-tier-badge t2 mono">2</div>
          <div className="gm-tier-copy">
            <div className="gm-tier-title">{t.sessiongraph.inspectorLayer2Title}</div>
            <div className="gm-tier-desc">{t.sessiongraph.inspectorLayer2Desc}</div>
          </div>
        </div>
        <div className="gm-tier-item">
          <div className="gm-tier-badge t3 mono">3</div>
          <div className="gm-tier-copy">
            <div className="gm-tier-title">{t.sessiongraph.inspectorLayer3Title}</div>
            <div className="gm-tier-desc">{t.sessiongraph.inspectorLayer3Desc}</div>
          </div>
        </div>
      </div>

      <div className="gm-dash-footer mono">{t.sessiongraph.keyboardHint}</div>
    </div>
  );
};
