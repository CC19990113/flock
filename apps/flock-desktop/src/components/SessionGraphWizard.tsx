import type React from "react";
import { sourceProgress, validIndexReport, type SyncRunState } from "../features/sessiongraph/sync/model";
import { computeOrbitLayout } from "../features/sessiongraph/sync/model/orbit";
import { SyncAlerts } from "../features/sessiongraph/sync/view/SyncAlerts";
import { syncMetrics } from "../features/sessiongraph/sync/view/metrics";
import { SyncReport, syncFailures } from "../features/sessiongraph/sync/view/SyncReport";
import { useFeed } from "../features/sessiongraph/sync/view/useFeed";
import { useOrbitVisibility, useSyncWizard } from "../features/sessiongraph/sync/view/useSyncWizard";
import {
  CheckCircle2,
  FolderGit2,
  Play,
  Radar,
  RefreshCw,
  Search,
  ShieldCheck,
  Sparkles,
  Terminal,
  TriangleAlert,
} from "lucide-react";
import { formatBytes } from "../api";
import { usePreferences } from "../PreferencesContext";
import { formatCounts } from "../formatCounts";
import { fmt } from "../i18n";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ModalDialog } from "./ui/Dialog";
import { cn } from "@/lib/utils";
import { SessionGraphRingParticles } from "./SessionGraphRingParticles";
import { normalizeSessionGraphSource } from "./memory/memoryUtils";
import type {
  SessionGraphProgressPayload,
  SessionGraphSetupResponse,
  SessionGraphSourceProgress,
} from "../types";

interface SessionGraphWizardProps {
  isOpen: boolean;
  initialSetup: SessionGraphSetupResponse | null;
  syncing: boolean;
  expectedRunId: string | null;
  setupError: string | null;
  pollError: SyncRunState["pollError"];
  onRetrySetup: () => void;
  onSyncPending: (pending: boolean) => void;
  progress: SessionGraphProgressPayload | null;
  onClose: () => void;
  onOpenSearch: () => void;
  onSyncStarted: (runId: string) => void;
}

const SOURCE_COLOR: Record<string, string> = {
  dsh: "var(--primary)",
  antigravity: "var(--success)",
  chatgpt: "var(--blue)",
  codex: "var(--blue)",
  claude: "var(--warning)",
  claude_code: "var(--warning)",
  grok: "#14b8a6",
  grok_build: "#14b8a6",
  cursor: "#14b8a6",
  codebuddy: "#14b8a6",
  codebuddy_cn: "#14b8a6",
  zcode: "var(--purple)",
  qoder: "var(--success)",
  qodercli: "var(--success)",
  kimi: "var(--blue)",
  kimi_code: "var(--blue)",
  pi: "var(--purple)",
  flock_rooms: "var(--muted-foreground)",
};

const SOURCE_SHORT: Record<string, string> = {
  dsh: "DSH",
  antigravity: "Antigravity",
  chatgpt: "ChatGPT",
  codex: "ChatGPT",
  claude: "Claude",
  claude_code: "Claude",
  grok: "Grok Build",
  grok_build: "Grok Build",
  cursor: "Grok Build",
  codebuddy: "CodeBuddy CN",
  codebuddy_cn: "CodeBuddy CN",
  zcode: "ZCode",
  qoder: "Qoder",
  qodercli: "Qoder",
  kimi: "Kimi Code",
  kimi_code: "Kimi Code",
  pi: "Pi",
  flock_rooms: "Rooms",
};

function getFeedTagColor(tag: string): string {
  const source = normalizeSessionGraphSource(tag);
  if (source === "sqlite") return "var(--success)";
  if (source === "scan") return "var(--blue)";
  return SOURCE_COLOR[source] ?? "var(--primary)";
}

function splitFeedLine(line: string): { tag: string | null; rest: string } {
  const match = line.match(/^\[([^\]]+)\]\s*(.*)$/);
  if (!match) return { tag: null, rest: line };
  return { tag: match[1], rest: match[2] };
}

export const SessionGraphWizard: React.FC<SessionGraphWizardProps> = (props) =>
  props.isOpen ? <WizardModal {...props} /> : null;

function WizardModal(props: SessionGraphWizardProps) {
  const { isOpen, onClose, onOpenSearch } = props;
  const { t, resolvedLocale } = usePreferences();
  const {
    stage,
    status,
    progress,
    selectedSources,
    discovered,
    setSelectedSources,
    toggleSource,
    selectedSummary,
    starting,
    canStart,
    handleStartSync,
    discoverError,
    startError,
    runDiscovery,
    messages,
    online,
    scanning,
  } = useSyncWizard(props);
  const { body: feedBodyRef, entries: feedEntries, onScroll: handleFeedScroll } = useFeed(
    stage === "syncing" || stage === "done" ? progress : null
  );
  const { value: pct, animate } = status;
  const { ref: orbitRef, moving } = useOrbitVisibility(animate);
  const isDone = stage === "done";
  const hasSyncError = status.phase === "error";
  const stopped = !status.running && !isDone;
  const failures = isDone ? syncFailures(progress?.report).length : 0;
  const invalidReport = isDone && !!progress?.report && !validIndexReport(progress.report);
  const doneColor = failures || invalidReport ? "var(--warning)" : "var(--success)";
  const ringColor = isDone ? doneColor : hasSyncError ? "var(--destructive)" : "var(--primary)";
  const pctLabel = pct === null ? "—" : pct + "%";
  const activePerSource: SessionGraphSourceProgress[] =
    progress?.per_source && progress.per_source.length > 0
      ? progress.per_source
      : selectedSources.map((source) => ({
          source,
          discovered: 0,
          processed: 0,
          entries: 0,
          status: "pending",
        }));

  const { processed, total, entries, duration, rate } = syncMetrics(progress);

  const phaseKey = status.phase ?? messages.waiting;
  const phaseLabel = t.wizard.phaseLabels[phaseKey] ?? phaseKey;

  const ringRadius = 40;
  const ringCircumference = 2 * Math.PI * ringRadius;
  const ringOffset = ringCircumference * (1 - (pct ?? 0) / 100);
  const orbit = computeOrbitLayout(activePerSource, source => {
    const key = normalizeSessionGraphSource(source);
    return SOURCE_SHORT[key] ?? source;
  });
  const compactOrbit = orbit.compact;

  return (
    <ModalDialog
      open={isOpen}
      onOpenChange={(open) => {
        if (!open && !starting) onClose();
      }}
      busy={starting}
      disableClose={status.running}
      ariaLabel={t.wizard.title}
      closeLabel={t.wizard.skipBtn}
      panelClassName="w-full max-w-3xl !rounded-xl !border !border-border !bg-card !text-card-foreground !shadow-xl"
      bodyStyle={{ gap: 16 }}
      footerStyle={{ justifyContent: "space-between", flexWrap: "wrap" }}
      title={
        <div className="flex items-center gap-3">
          <div className="inline-flex size-9 shrink-0 items-center justify-center rounded-xl bg-primary/12 text-primary dark:bg-primary/20 dark:text-indigo-300">
            <Sparkles size={16} aria-hidden="true" />
          </div>
          <div>
            <div className="text-sm font-semibold text-foreground">{t.wizard.title}</div>
            <div className="text-xs font-normal text-muted-foreground">{t.wizard.subtitle}</div>
          </div>
        </div>
      }
      footer={
        <>
          {stage === "select" && (
            <>
              <span role="status" className="text-xs text-muted-foreground">
                {formatCounts(t.wizard.summarySelected, {
                  sources: selectedSummary.count,
                  sessions: selectedSummary.sessions,
                  size: formatBytes(selectedSummary.bytes),
                })}
              </span>
              <div className="flex items-center gap-2">
                <Button type="button" variant="outline" disabled={starting} onClick={onClose}>
                  {t.wizard.skipBtn}
                </Button>
                <Button type="button" disabled={!canStart} onClick={() => void handleStartSync()}>
                  <Play size={13} />
                  {t.wizard.startSyncBtn}
                </Button>
              </div>
            </>
          )}

          {stage === "discovering" && (
            <>
              <span />
              <Button type="button" variant="outline" onClick={onClose}>
                {t.wizard.skipBtn}
              </Button>
            </>
          )}

          {stage === "syncing" && (
            <>
              <span />
              <div className="flex items-center gap-2">
                {stopped && (
                  <Button type="button" variant="outline" onClick={() => void runDiscovery()}>
                    {t.wizard.retrySyncBtn}
                  </Button>
                )}
                <Button type="button" disabled={starting} onClick={onClose}>
                  {stopped ? t.wizard.enterConsoleBtn : t.wizard.runInBgBtn}
                </Button>
              </div>
            </>
          )}

          {stage === "done" && (
            <>
              <Button type="button" variant="outline" size="sm" onClick={() => void runDiscovery()}>
                <RefreshCw size={12} />
                {t.wizard.resyncBtn}
              </Button>
              <div className="flex items-center gap-2">
                <Button type="button" variant="outline" disabled={starting} onClick={onClose}>
                  {t.wizard.enterConsoleBtn}
                </Button>
                <Button type="button" disabled={starting} onClick={onOpenSearch}>
                  <Search size={13} />
                  {t.wizard.openSearchBtn}
                </Button>
              </div>
            </>
          )}
        </>
      }
    >
      <SyncAlerts
            online={online}
            setupError={props.setupError}
            pollError={props.pollError}
            onRetrySetup={props.onRetrySetup}
            onRetrySync={stage === "syncing" ? runDiscovery : undefined}
          />

          {stage === "discovering" && (
            <div className="flex flex-col items-center justify-center gap-3 py-12 text-center" role="status" aria-live="polite">
              <div className="relative flex size-24 items-center justify-center">
                <span className="absolute inset-0 animate-ping rounded-full bg-primary/12" aria-hidden="true" />
                <span className="absolute inset-2 rounded-full border border-primary/25" aria-hidden="true" />
                <span className="relative inline-flex size-14 items-center justify-center rounded-full bg-primary/15 text-primary dark:text-indigo-300">
                  <Radar size={26} aria-hidden="true" />
                </span>
              </div>
              <div className="text-sm font-semibold text-foreground">{t.wizard.discoveringTitle}</div>
              <p className="max-w-md text-xs text-muted-foreground">{t.wizard.discoveringDesc}</p>
            </div>
          )}

          {stage === "select" && (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div role="status" aria-live="polite" className="text-sm font-semibold text-foreground">
                    {t.wizard.selectTitle}
                  </div>
                  <div className="text-xs text-muted-foreground">{t.wizard.selectDesc}</div>
                </div>
                <div className="flex items-center gap-1.5">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={starting || !discovered.some((s) => s.available)}
                    onClick={() =>
                      setSelectedSources(discovered.filter((s) => s.available).map((s) => s.source))
                    }
                  >
                    {t.wizard.selectAll}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    disabled={starting}
                    onClick={() => setSelectedSources([])}
                  >
                    {t.wizard.clearAll}
                  </Button>
                </div>
              </div>

              {(discoverError || startError) && (
                <div
                  role="alert"
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
                >
                  <span>{discoverError || startError}</span>
                  {online && discoverError && (
                    <Button type="button" variant="outline" size="sm" onClick={runDiscovery}>
                      {messages.rescan}
                    </Button>
                  )}
                </div>
              )}

              {online && !discoverError && !discovered.some(row => row.available) && (
                <div
                  role="status"
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-secondary/50 px-3 py-2 text-xs text-muted-foreground"
                >
                  <span>{messages.empty}</span>
                  <Button type="button" variant="outline" size="sm" disabled={scanning || starting} onClick={runDiscovery}>
                    {messages.rescan}
                  </Button>
                </div>
              )}

              <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2" role="group" aria-label={t.wizard.selectTitle}>
                {discovered.map((src) => {
                  const disabled = !src.available || starting;
                  const checked = src.available && selectedSources.includes(src.source);
                  const accentColor = SOURCE_COLOR[normalizeSessionGraphSource(src.source)] ?? "var(--primary)";
                  return (
                    <button
                      key={src.source}
                      type="button"
                      disabled={disabled}
                      aria-disabled={disabled}
                      className={cn(
                        "flex cursor-pointer flex-col gap-2 rounded-xl border p-3 text-left transition-all outline-none",
                        "focus-visible:ring-2 focus-visible:ring-ring",
                        checked
                          ? "border-primary/55 bg-primary/8 shadow-xs dark:bg-primary/14"
                          : "border-transparent bg-secondary/45 hover:bg-secondary/75",
                        disabled && "cursor-not-allowed opacity-55 hover:bg-secondary/45"
                      )}
                      onClick={() => {
                        if (!disabled) toggleSource(src.source);
                      }}
                      aria-pressed={checked}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex min-w-0 items-center gap-2">
                          <span
                            className="size-2.5 shrink-0 rounded-full"
                            style={{ background: accentColor }}
                          />
                          <span className="truncate text-xs font-semibold text-foreground" title={src.display_name || src.source}>
                            {src.display_name || src.source}
                          </span>
                        </div>
                        <Badge variant={src.available ? "success" : "secondary"} className="shrink-0 text-[10px]">
                          {src.available ? t.wizard.availableBadge : t.wizard.unavailableBadge}
                        </Badge>
                      </div>

                      <div className="truncate font-mono text-[10px] text-muted-foreground" title={src.root_path}>
                        {src.root_path}
                      </div>

                      <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
                        <span>{formatCounts(t.wizard.sessionsCount, { count: src.session_count })}</span>
                        <span className="font-mono tabular-nums">{formatBytes(src.total_bytes)}</span>
                      </div>

                      {!!src.workspaces_sample?.length && (
                        <div className="flex flex-wrap gap-1">
                          {src.workspaces_sample.slice(0, 3).map((ws) => {
                            const label = ws.split(/[/\\]/).filter(Boolean).pop() || ws;
                            return (
                              <span
                                key={ws}
                                className="inline-flex max-w-[140px] items-center gap-1 rounded-md bg-background/70 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground"
                                title={ws}
                              >
                                <FolderGit2 size={10} className="shrink-0" />
                                <span className="truncate">{label}</span>
                              </span>
                            );
                          })}
                        </div>
                      )}
                    </button>
                  );
                })}
              </div>

              <div className="flex items-center gap-2 rounded-lg bg-emerald-500/10 px-3 py-2 text-xs text-emerald-800 dark:bg-emerald-400/14 dark:text-emerald-200">
                <ShieldCheck size={15} className="shrink-0" aria-hidden="true" />
                <span>{t.wizard.zeroInterferenceBadge}</span>
              </div>
            </>
          )}

          {(stage === "syncing" || stage === "done") && (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2.5">
                  {failures || invalidReport || hasSyncError ? (
                    <TriangleAlert aria-hidden size={18} style={{ color: ringColor }} />
                  ) : isDone ? (
                    <CheckCircle2 size={18} className="text-emerald-600 dark:text-emerald-400" />
                  ) : (
                    <RefreshCw size={16} className={cn("text-primary", animate && "animate-spin")} />
                  )}
                  <div role="status" aria-live="polite" className="break-words">
                    <div
                      className="text-sm font-semibold text-foreground"
                      style={failures ? { color: doneColor } : undefined}
                    >
                      {invalidReport
                        ? messages.invalidReport
                        : failures === 1
                          ? messages.partialOne
                          : failures
                            ? fmt(messages.partial, { count: failures })
                            : isDone
                              ? t.wizard.doneTitle
                              : hasSyncError
                                ? messages.failed
                                : status.phase === "cancelled"
                                  ? messages.cancelled
                                  : stopped
                                    ? messages.stopped
                                    : t.wizard.syncingTitle}
                    </div>
                    <div className="text-xs text-muted-foreground">
                      {fmt(t.wizard.syncingSubtitle, { phase: phaseLabel })}
                      {progress?.current_workspace ? ` · ${progress.current_workspace}` : ""}
                    </div>
                  </div>
                </div>
                <Badge
                  variant={
                    failures || invalidReport
                      ? "warning"
                      : isDone
                        ? "success"
                        : hasSyncError
                          ? "destructive"
                          : stopped
                            ? "secondary"
                            : "default"
                  }
                  role="progressbar"
                  aria-label={t.wizard.syncingTitle}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={pct ?? undefined}
                  className="font-mono text-xs"
                >
                  {pctLabel}
                </Badge>
              </div>

              {hasSyncError && (
                <div
                  role="alert"
                  className="rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
                >
                  {status.error || messages.failed}
                </div>
              )}

              {/* Animated Orbital Constellation SVG Graph + Ring Particles */}
              <div className="flex items-center justify-center rounded-xl bg-secondary/35 p-3">
                <div
                  className="relative mx-auto w-full"
                  ref={orbitRef}
                  style={{
                    aspectRatio: `${orbit.width} / ${orbit.height}`,
                    maxWidth: compactOrbit ? "100%" : 560,
                  }}
                >
                  <svg
                    viewBox={orbit.viewBox}
                    className="block h-full w-full"
                    role="img"
                    aria-label={t.wizard.syncingTitle}
                  >
                    <defs>
                      <radialGradient id="sgCoreGlow" cx="50%" cy="50%" r="50%">
                        <stop offset="0%" stopColor={ringColor} stopOpacity="0.34" />
                        <stop offset="100%" stopColor={ringColor} stopOpacity="0" />
                      </radialGradient>
                      <filter id="sgRingGlow" x="-40%" y="-40%" width="180%" height="180%">
                        <feGaussianBlur stdDeviation="2.6" result="blur" />
                        <feMerge>
                          <feMergeNode in="blur" />
                          <feMergeNode in="SourceGraphic" />
                        </feMerge>
                      </filter>
                    </defs>

                    <circle r="82" fill="url(#sgCoreGlow)" />
                    {orbit.rings.map(({ rx, ry }) => (
                      <ellipse
                        key={rx}
                        rx={rx}
                        ry={ry}
                        fill="none"
                        stroke={ringColor}
                        strokeOpacity="0.28"
                        strokeDasharray="2 6"
                      />
                    ))}

                    {activePerSource.map((sp, idx) => {
                      const pos = orbit.nodes[idx];
                      const midY = pos.y / 2 - (pos.y < 0 ? 16 : -16);
                      const pathD = `M ${pos.x} ${pos.y} Q ${pos.x / 2} ${midY} 0 0`;
                      const pathId = `sg-conduit-${sp.source}`;
                      const isSourceDone = sourceProgress(sp, isDone).done;
                      const isSourceDegraded = sp.status.startsWith("degraded(");
                      const isSourceActive =
                        status.running &&
                        !isSourceDone &&
                        (sp.status === "parsing" ||
                          sp.status === "scanning" ||
                          sp.status === "writing" ||
                          (isSourceDegraded && (sp.discovered > 0 || sp.processed > 0)));
                      const sourceColor =
                        SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--primary)";
                      const color = isSourceDone
                        ? doneColor
                        : isSourceDegraded
                          ? "var(--warning)"
                          : isSourceActive
                            ? sourceColor
                            : "var(--muted-foreground)";
                      const emphasized = isSourceActive || isSourceDone || isSourceDegraded;

                      return (
                        <g key={sp.source}>
                          <path
                            id={pathId}
                            d={pathD}
                            fill="none"
                            stroke={color}
                            strokeWidth={emphasized ? 2.2 : 1.5}
                            strokeOpacity={emphasized ? 0.85 : 0.45}
                            strokeDasharray={
                              isSourceActive
                                ? "6 6"
                                : isSourceDone || isSourceDegraded
                                  ? undefined
                                  : "3 5"
                            }
                          />
                          {moving && isSourceActive && (
                            <circle r="3.6" fill={color}>
                              <animateMotion dur="1.3s" repeatCount="indefinite" path={pathD} />
                            </circle>
                          )}
                        </g>
                      );
                    })}

                    <g>
                      <circle
                        r={ringRadius + 9}
                        fill="none"
                        stroke={ringColor}
                        strokeOpacity="0.28"
                        strokeWidth="1.2"
                        strokeDasharray="3 6"
                      />
                      <circle
                        r={ringRadius}
                        fill="var(--card)"
                        stroke="var(--border)"
                        strokeWidth="6"
                      />
                      <circle
                        r={ringRadius}
                        fill="none"
                        stroke={ringColor}
                        strokeWidth="6"
                        strokeLinecap="round"
                        strokeDasharray={ringCircumference}
                        strokeDashoffset={ringOffset}
                        transform="rotate(-90)"
                        filter="url(#sgRingGlow)"
                        style={{
                          transition: moving ? "stroke-dashoffset 220ms ease, stroke 240ms ease" : "none",
                        }}
                      />
                      <text
                        textAnchor="middle"
                        dy="-2"
                        fill="var(--foreground)"
                        fontSize="15"
                        fontWeight="700"
                        className="font-mono"
                      >
                        {pctLabel}
                      </text>
                      <text
                        textAnchor="middle"
                        dy="14"
                        fill="var(--muted-foreground)"
                        fontSize="9.5"
                        fontWeight="600"
                      >
                        SessionGraph
                      </text>
                    </g>

                    {activePerSource.map((sp, idx) => {
                      const pos = orbit.nodes[idx];
                      const isSourceDone = sourceProgress(sp, isDone).done;
                      const isSourceDegraded = sp.status.startsWith("degraded(");
                      const isSourceActive =
                        status.running &&
                        !isSourceDone &&
                        (sp.status === "parsing" ||
                          sp.status === "scanning" ||
                          sp.status === "writing" ||
                          (isSourceDegraded && (sp.discovered > 0 || sp.processed > 0)));
                      const sourceColor =
                        SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--primary)";
                      const nodeColor = isSourceDone
                        ? doneColor
                        : isSourceDegraded
                          ? "var(--warning)"
                          : sourceColor;
                      const { label, countText, width: pillW, height: pillH } = pos;
                      const halfH = pillH / 2;
                      const halfW = pillW / 2;
                      const dotX = -halfW + (compactOrbit ? 12 : 15);
                      const textX = -halfW + (compactOrbit ? 21 : 26);
                      return (
                        <g key={sp.source} transform={`translate(${pos.x}, ${pos.y})`}>
                          <title>{pos.title}</title>
                          <rect
                            x={-halfW}
                            y={-halfH}
                            width={pillW}
                            height={pillH}
                            rx={halfH}
                            fill="var(--card)"
                            stroke={
                              isSourceActive || isSourceDone || isSourceDegraded
                                ? nodeColor
                                : "var(--border-strong)"
                            }
                            strokeWidth={isSourceActive || isSourceDegraded ? 2 : 1.2}
                          />
                          <circle cx={dotX} cy="0" r={compactOrbit ? 3.8 : 4.5} fill={nodeColor} />
                          <text
                            x={textX}
                            y={compactOrbit ? "-1.5" : "-2"}
                            fill="var(--foreground)"
                            fontSize={compactOrbit ? "9.5" : "10.5"}
                            fontWeight="650"
                          >
                            {label}
                          </text>
                          <text
                            x={textX}
                            y={compactOrbit ? "9.5" : "11"}
                            fill="var(--muted-foreground)"
                            fontSize={compactOrbit ? "8.2" : "9"}
                            className="font-mono"
                          >
                            {countText}
                          </text>
                        </g>
                      );
                    })}
                  </svg>
                  <SessionGraphRingParticles
                    viewWidth={orbit.width}
                    viewHeight={orbit.height}
                    pct={pct ?? 0}
                    isDone={isDone}
                    isError={hasSyncError}
                    active={moving}
                  />
                </div>
              </div>

              {/* Telemetry Strip */}
              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                <div className="flex flex-col gap-0.5 rounded-xl bg-secondary/45 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.wizard.metricProcessed}</span>
                  <span className="text-sm font-semibold text-foreground tabular-nums">
                    <span className="sg-telemetry-val mono">
                      {processed} / {total}
                    </span>
                  </span>
                </div>
                <div className="flex flex-col gap-0.5 rounded-xl bg-secondary/45 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.wizard.metricEntries}</span>
                  <span className="text-sm font-semibold text-foreground tabular-nums">
                    <span className="sg-telemetry-val mono">
                      {entries?.toLocaleString(resolvedLocale) ?? "—"}
                    </span>
                  </span>
                </div>
                <div className="flex flex-col gap-0.5 rounded-xl bg-secondary/45 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.wizard.metricThroughput}</span>
                  <span className="text-sm font-semibold text-foreground tabular-nums">
                    <span className="sg-telemetry-val mono">
                      {rate == null ? "—" : fmt(t.wizard.unitSessPerSec, { rate })}
                    </span>
                  </span>
                </div>
                <div className="flex flex-col gap-0.5 rounded-xl bg-secondary/45 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.wizard.metricElapsed}</span>
                  <span className="text-sm font-semibold text-foreground tabular-nums">
                    <span className="sg-telemetry-val mono">{duration}</span>
                  </span>
                </div>
              </div>

              {/* Per-Source Progress Bars */}
              <div className="flex flex-col gap-2 rounded-xl bg-secondary/35 p-3">
                {activePerSource.map((sp) => {
                  const { done, value: ratio, status: sourceStatus } = sourceProgress(sp, isDone);
                  const statusLabel = t.wizard.sourceStatus[sourceStatus] ?? sourceStatus;
                  const counts = `${sp.processed}/${sp.discovered} · ${sp.entries?.toLocaleString(resolvedLocale) ?? "—"}`;
                  return (
                    <div key={sp.source} className="flex flex-col gap-1">
                      <div className="flex items-center justify-between gap-2 text-[11px]">
                        <span className="truncate font-semibold text-foreground" title={sp.source}>
                          {SOURCE_SHORT[normalizeSessionGraphSource(sp.source)] ?? sp.source}
                        </span>
                        <span className="truncate font-mono text-muted-foreground" title={counts}>
                          {counts}
                        </span>
                        <span
                          className="shrink-0 font-medium text-muted-foreground"
                          style={done ? { color: doneColor } : undefined}
                        >
                          {statusLabel}
                          {ratio !== null && ` · ${ratio}%`}
                        </span>
                      </div>
                      <div
                        className="h-1.5 w-full overflow-hidden rounded-full bg-secondary"
                        role="progressbar"
                        aria-label={sp.source}
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-valuenow={ratio ?? undefined}
                      >
                        <div
                          className="h-full rounded-full transition-all"
                          style={{
                            width: `${ratio ?? 0}%`,
                            transition: animate ? undefined : "none",
                            background: done
                              ? doneColor
                              : SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--primary)",
                          }}
                        />
                      </div>
                    </div>
                  );
                })}
              </div>

              {/* Live Terminal Feed */}
              <div className="overflow-hidden rounded-xl border border-border bg-secondary/35">
                <div className="flex items-center gap-2 border-b border-border/70 bg-secondary/60 px-3 py-1.5 text-[11px] font-medium text-muted-foreground">
                  <Terminal size={12} aria-hidden="true" />
                  <span>{t.wizard.liveFeedTitle}</span>
                  {status.running && (
                    <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                      {animate && <span className="size-1.5 animate-pulse rounded-full bg-emerald-500" />}
                      {t.wizard.liveFeedLive}
                    </span>
                  )}
                  {feedEntries.length > 0 && (
                    <span className="ml-auto font-mono text-[10px] tabular-nums">{feedEntries.length}</span>
                  )}
                </div>
                <div
                  ref={feedBodyRef}
                  className="max-h-44 overflow-y-auto px-3 py-2 font-mono text-[11px] leading-relaxed text-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                  role="region"
                  aria-label={t.wizard.liveFeedTitle}
                  tabIndex={0}
                  onScroll={handleFeedScroll}
                >
                  {feedEntries.length > 0 ? (
                    feedEntries.map((entry) => {
                      const { tag, rest } = splitFeedLine(entry.text);
                      return (
                        <div key={entry.seq} className="flex gap-1.5 break-all">
                          {tag ? (
                            <>
                              <span className="shrink-0 font-semibold" style={{ color: getFeedTagColor(tag) }}>
                                [{tag}]
                              </span>
                              <span>{rest}</span>
                            </>
                          ) : (
                            <span>{entry.text}</span>
                          )}
                        </div>
                      );
                    })
                  ) : (
                    <div className="text-muted-foreground">{t.wizard.liveFeedEmpty}</div>
                  )}
                  {status.running && (
                    <div className="flex items-center gap-1.5 text-muted-foreground">
                      {animate && <span className="inline-block h-3 w-1.5 animate-pulse rounded-xs bg-primary" aria-hidden="true" />}
                      <span>{phaseKey === "writing" ? t.wizard.liveFeedWritingHint : phaseLabel}</span>
                    </div>
                  )}
                </div>
              </div>

              {status.terminal && progress && <SyncReport progress={progress} classic />}
            </>
          )}
    </ModalDialog>
  );
}
