import React from "react";
import { AlertTriangle, Brain, ExternalLink, Info, RefreshCw } from "lucide-react";
import { formatBytes, formatDateTime } from "../../api";
import { countValue } from "../../formatCounts";
import { fmt } from "../../i18n";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { usePreferences } from "../../PreferencesContext";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { UiTooltip } from "../ui/Tooltip";
import { cn } from "@/lib/utils";
import type {
  SessionGraphRecallCard,
  SessionGraphSourceStat,
  SessionGraphStatusResponse,
  SessionGraphRemoteError,
  SessionGraphWarnings,
} from "../../types";
import { feedKey } from "../../features/sessiongraph/query/model/feed";
import { MemoryEmbeddingPanel } from "./MemoryEmbeddingPanel";
import { MemoryRefinerPanel } from "./MemoryRefinerPanel";
import {
  parseDigestSegments,
  sourceBadgeClass,
  sourceDotClass,
  SOURCE_COLOR_VAR,
} from "./memoryUtils";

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
        <Badge variant="warning" role="status" className="w-fit">
          {reason || t.sessiongraph.degradedBadge}
        </Badge>
      )}
      {warnings?.unavailableNodes?.map(node => (
        <div
          className="rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          role="status"
          key={node.hubId}
        >
          {node.displayName || node.hubId} · {node.reason}
        </div>
      ))}
      {warnings?.remoteErrors?.map(error => (
        <div
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          role="alert"
          key={error.hubId}
        >
          <span>
            {error.displayName || error.hubId}: {error.error}
            {typeof error.status === "number" && ` · ${error.status}`}
            {typeof error.code === "string" && ` · ${error.code}`}
          </span>
          <Button
            type="button"
            variant="outline"
            size="sm"
            aria-label={`${t.app.retry} ${error.displayName || error.hubId}`}
            title={`${t.app.retry} ${error.displayName || error.hubId}`}
            disabled={busy || error.retryable === false || !error.hubId.trim() || /^all$/i.test(error.hubId.trim())}
            onClick={() => onRetryNode(error)}
            className="h-7 px-2.5 text-xs"
          >
            {t.app.retry}
          </Button>
        </div>
      ))}
    </>
  );
}

interface MemoryDashboardProps extends MemoryWarningsProps {
  online: boolean;
  showModelSettings?: boolean;
  onEmbeddingChange?: () => void;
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

function ModelSection({ title, children }: { title: string; children: React.ReactNode }) {
  const [open, setOpen] = React.useState(false);
  return (
    <details onToggle={event => setOpen(event.currentTarget.open)} className="min-w-0">
      <summary className="cursor-pointer rounded-md py-2.5 text-xs font-semibold text-foreground marker:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring">
        {title}
      </summary>
      {open && <div className="pb-3">{children}</div>}
    </details>
  );
}

export const MemoryDashboard: React.FC<MemoryDashboardProps> = ({
  online,
  showModelSettings = true,
  onEmbeddingChange,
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
  const locale = resolvedLocale === "zh-CN" ? "zh" : "en";

  if (!online) {
    return (
      <div className="gm-dashboard flex h-full items-center justify-center bg-transparent bg-none p-6 text-sm text-muted-foreground" role="status">
        {resolvedLocale === "zh-CN" ? "离线" : "Offline"}
      </div>
    );
  }

  const tierItems = [
    {
      badge: "L1",
      badgeClass: "bg-indigo-500/14 text-indigo-700 dark:bg-indigo-400/20 dark:text-indigo-200",
      title: t.sessiongraph.inspectorLayer1Title,
      desc: t.sessiongraph.inspectorLayer1Desc,
      hasInfo: true,
    },
    {
      badge: "L2",
      badgeClass: "bg-blue-500/14 text-blue-700 dark:bg-blue-400/20 dark:text-blue-200",
      title: t.sessiongraph.inspectorLayer2Title,
      desc: t.sessiongraph.inspectorLayer2Desc,
      hasInfo: false,
    },
    {
      badge: "L3",
      badgeClass: "bg-violet-500/14 text-violet-700 dark:bg-violet-400/20 dark:text-violet-200",
      title: t.sessiongraph.inspectorLayer3Title,
      desc: t.sessiongraph.inspectorLayer3Desc,
      hasInfo: false,
    },
    {
      badge: "L4",
      badgeClass: "bg-emerald-500/14 text-emerald-800 dark:bg-emerald-400/20 dark:text-emerald-200",
      title: resolvedLocale === "zh-CN" ? "原文事件证据 (event)" : "Raw event evidence (event)",
      desc:
        resolvedLocale === "zh-CN"
          ? "按精确 seq 按需拉取单条原始事件，避免整段历史塞爆上下文。"
          : "Fetch one exact raw event by seq on demand without bloating context.",
      hasInfo: false,
    },
  ];

  return (
    <div className="gm-dashboard flex h-full flex-col gap-4 overflow-y-auto bg-transparent bg-none p-4 sm:p-5">
      {errorMsg && (
        <div
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
          role="alert"
        >
            <span className="inline-flex min-w-0 max-w-full items-center gap-2">
              <AlertTriangle size={15} className="shrink-0" aria-hidden="true" />
              <span className="min-w-0 wrap-anywhere">{errorMsg}</span>
          </span>
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={onRetry} className="h-7 px-2.5 text-xs">
            {t.app.retry}
          </Button>
        </div>
      )}
      <MemoryWarnings warnings={warnings} busy={busy} onRetryNode={onRetryNode} />

      <div className="flex items-start gap-3">
        <div className="inline-flex size-10 shrink-0 items-center justify-center rounded-xl bg-primary/12 text-primary dark:bg-primary/20 dark:text-indigo-300">
          <Brain size={20} aria-hidden="true" />
        </div>
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-sm font-semibold tracking-tight text-foreground">
              {t.sessiongraph.inspectorEmptyTitle}
            </h2>
            <Badge variant="secondary" className="font-mono text-[10px]">
              {resolvedLocale === "zh-CN" ? "SessionGraph v7 · 10 源" : "SessionGraph v7 · 10 sources"}
            </Badge>
          </div>
          <p className="text-xs leading-relaxed text-muted-foreground">
            {t.sessiongraph.inspectorEmptyDesc}
          </p>
        </div>
      </div>

      {status?.indexed && (
        <>
          {/* 4-Card KPI Strip (borderless tonal elevation to keep nested borders <= 2) */}
          <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
            <div className="flex flex-col gap-1 rounded-xl bg-secondary/55 px-3 py-2.5">
              <span className="text-[11px] font-medium text-muted-foreground">
                {t.sessiongraph.metricSessions}
              </span>
              <span className="text-lg font-semibold tracking-tight text-foreground tabular-nums">
                <span className="gm-kpi-val mono">
                  {countValue(status.sessions)?.toLocaleString(resolvedLocale) ?? "—"}
                </span>
              </span>
            </div>
            <div className="flex flex-col gap-1 rounded-xl bg-indigo-500/10 px-3 py-2.5 dark:bg-indigo-400/14">
              <span className="text-[11px] font-medium text-indigo-700 dark:text-indigo-200">
                {t.sessiongraph.metricDigests}
              </span>
              <span className="text-lg font-semibold tracking-tight text-foreground tabular-nums">
                <span className="gm-kpi-val mono">
                  {countValue(status.digests ?? 0)?.toLocaleString(resolvedLocale) ?? "—"}
                </span>
              </span>
            </div>
            <div className="flex flex-col gap-1 rounded-xl bg-secondary/55 px-3 py-2.5">
              <span className="text-[11px] font-medium text-muted-foreground">
                {t.sessiongraph.metricWorkspaces}
              </span>
              <span className="text-lg font-semibold tracking-tight text-foreground tabular-nums">
                <span className="gm-kpi-val mono">
                  {countValue(status.workspaces)?.toLocaleString(resolvedLocale) ?? "—"}
                </span>
              </span>
            </div>
            <div className="flex flex-col gap-1 rounded-xl bg-secondary/55 px-3 py-2.5">
              <span className="text-[11px] font-medium text-muted-foreground">
                {t.sessiongraph.metricSize}
              </span>
              <span className="text-lg font-semibold tracking-tight text-foreground tabular-nums">
                <span className="gm-kpi-val mono">{formatBytes(status.bytes)}</span>
              </span>
            </div>
          </div>

          {/* Cross-Harness Source Distribution */}
          {sourceStats.length > 0 && (
            <div className="flex flex-col gap-2.5 rounded-xl bg-secondary/35 p-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-xs font-semibold text-foreground">
                  {t.sessiongraph.sourceMapTitle}
                </span>
                {!!status.indexedAt && (
                  <span className="font-mono text-[11px] text-muted-foreground">
                    {fmt(t.sessiongraph.lastSyncedLabel, {
                      time: formatDateTime(status.indexedAt, resolvedLocale),
                    })}
                  </span>
                )}
              </div>

              <div className="flex h-2 w-full overflow-hidden rounded-full bg-secondary" aria-hidden="true">
                {sourceStats.map((st) => {
                  const pct =
                    totalSourceSessions > 0
                      ? (st.sessions / totalSourceSessions) * 100
                      : 0;
                  if (pct <= 0) return null;
                  return (
                    <div
                      key={st.source}
                      className="h-full transition-all"
                      style={{
                        width: `${Math.max(pct, 1.2)}%`,
                        background: SOURCE_COLOR_VAR[st.source] ?? "var(--muted-foreground)",
                      }}
                      title={`${sourceLabel(st.source)}: ${st.sessions}`}
                    />
                  );
                })}
              </div>

              <div className="flex flex-col gap-1">
                {sourceStats.map((st) => {
                  const pct =
                    totalSourceSessions > 0
                      ? (st.sessions / totalSourceSessions) * 100
                      : 0;
                  const active = sourceFilter === st.source;
                  return (
                    <button
                      key={st.source}
                      type="button"
                      className={cn(
                        "grid cursor-pointer grid-cols-[minmax(90px,130px)_1fr_auto] items-center gap-2.5 rounded-lg px-2 py-1.5 text-left text-xs transition-colors outline-none",
                        "focus-visible:ring-2 focus-visible:ring-ring",
                        active
                          ? "bg-primary/14 text-foreground font-medium"
                          : "text-foreground/90 hover:bg-secondary/80"
                      )}
                      aria-pressed={active}
                      onClick={() => onSourceChange(active ? "" : st.source)}
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <span className={cn("size-2 shrink-0 rounded-full", sourceDotClass(st.source))} />
                        <span className="truncate" title={sourceLabel(st.source)}>
                          {sourceLabel(st.source)}
                        </span>
                      </span>
                      <span className="h-1.5 w-full overflow-hidden rounded-full bg-secondary">
                        <span
                          className="block h-full rounded-full transition-all"
                          style={{
                            width: `${Math.max(pct, 2)}%`,
                            background: SOURCE_COLOR_VAR[st.source] ?? "var(--muted-foreground)",
                          }}
                        />
                      </span>
                      <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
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
            <div className="flex flex-col gap-2">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-destructive dark:text-red-300">
                  <AlertTriangle size={13} aria-hidden="true" />
                  {t.sessiongraph.recentErrorsTitle}
                </span>
                <span className="text-[11px] text-muted-foreground">{t.sessiongraph.recentErrorsHint}</span>
              </div>

              {recentErrorsLoading && recentErrors.length === 0 ? (
                <div className="flex items-center gap-2 rounded-lg bg-secondary/45 px-3 py-2.5 text-xs text-muted-foreground" role="status">
                  <RefreshCw size={12} className="animate-spin" />
                  <span>{t.sessiongraph.searching}</span>
                </div>
              ) : (
                <div className="gm-err-list flex flex-col gap-1.5">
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
                        className="flex cursor-pointer flex-col gap-1 rounded-lg border-l-2 border-l-destructive/70 bg-secondary/45 px-3 py-2 text-left transition-colors outline-none hover:bg-secondary/80 focus-visible:ring-2 focus-visible:ring-ring"
                        onClick={() => onSelectErrorCard(card)}
                      >
                        <div className="flex items-center gap-2">
                          <Badge className={cn("shrink-0 text-[10px]", sourceBadgeClass(card.source))}>
                            {sourceLabel(card.source)}
                          </Badge>
                          <span className="min-w-0 flex-1 truncate text-xs font-medium text-foreground">
                            {card.title || t.sessiongraph.untitledSession}
                          </span>
                          <span className="shrink-0 font-mono text-[10px] text-muted-foreground tabular-nums">
                            {formatDateTime(card.time, resolvedLocale)}
                          </span>
                        </div>
                        <div className="line-clamp-2 font-mono text-[11px] text-muted-foreground break-all">
                          {preview}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </>
      )}

      {showModelSettings && (
        <div className="shrink-0 divide-y divide-border/70 rounded-xl bg-secondary/35 px-3.5">
          <ModelSection title={t.sessiongraph.embeddingSectionTitle}>
            <MemoryEmbeddingPanel locale={locale} onChange={onEmbeddingChange} />
          </ModelSection>
          <ModelSection title={t.sessiongraph.refinerSectionTitle}>
            <MemoryRefinerPanel locale={locale} />
          </ModelSection>
        </div>
      )}

      {/* L1–L4 Progressive Disclosure Ladder */}
      <div className="flex flex-col divide-y divide-border/70 rounded-xl bg-secondary/35 px-3.5 py-1">
        {tierItems.map((item) => (
          <div key={item.badge} className="flex items-start gap-3 py-2.5">
            <span
              className={cn(
                "mt-0.5 inline-flex h-5 w-7 shrink-0 items-center justify-center rounded-md font-mono text-[10px] font-semibold",
                item.badgeClass
              )}
            >
              {item.badge}
            </span>
            <div className="min-w-0 flex-1 space-y-0.5">
              <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
                <span>{item.title}</span>
                {item.hasInfo && (
                  <UiTooltip content={t.sessiongraph.engineTooltip}>
                    <span
                      className="inline-flex size-4 items-center justify-center rounded-full text-muted-foreground hover:text-foreground"
                      aria-label={t.sessiongraph.engineTooltip}
                    >
                      <Info size={11} />
                    </span>
                  </UiTooltip>
                )}
              </div>
              <p className="text-[11px] leading-relaxed text-muted-foreground">{item.desc}</p>
            </div>
          </div>
        ))}
      </div>

      <div className="mt-auto flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-3 text-[11px] text-muted-foreground">
        <span className="font-mono">{t.sessiongraph.keyboardHint}</span>
        <div className="flex flex-wrap items-center gap-2">
          <a
            className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
            href={
              resolvedLocale === "zh-CN"
                ? "https://cc19990113.github.io/flock/docs/memory/memory-v2-vault/"
                : "https://cc19990113.github.io/flock/docs/en/memory/memory-v2-vault/"
            }
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <ExternalLink size={11} aria-hidden="true" />
            <span>{resolvedLocale === "zh-CN" ? "记忆库 v2 文档" : "Memory v2 Docs"}</span>
          </a>
          <a
            className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
            href={
              resolvedLocale === "zh-CN"
                ? "https://cc19990113.github.io/flock/docs/memory/sessiongraph-v7/"
                : "https://cc19990113.github.io/flock/docs/en/memory/sessiongraph-v7/"
            }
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
