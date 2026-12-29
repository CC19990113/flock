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
import { ModalDialog } from "./ui/Dialog";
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
  pi: "var(--purple)",
  flock_rooms: "var(--text-secondary)",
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
  if (source === "sqlite") return "var(--green)";
  if (source === "scan") return "var(--blue)";
  return SOURCE_COLOR[source] ?? "var(--accent)";
}

function splitFeedLine(line: string): { tag: string | null; rest: string } {
  const match = line.match(/^\[([^\]]+)\]\s*(.*)$/);
  if (!match) return { tag: null, rest: line };
  return { tag: match[1], rest: match[2] };
}

export const SessionGraphWizard: React.FC<SessionGraphWizardProps> = (props) =>
  props.isOpen ? <LegacyWizard {...props} /> : null;

function LegacyWizard(props: SessionGraphWizardProps) {
  const { isOpen, onClose, onOpenSearch } = props;
  const { t, resolvedLocale } = usePreferences();
  const {
    stage, status, progress, selectedSources, discovered, setSelectedSources,
    toggleSource, selectedSummary, starting, canStart, handleStartSync,
    discoverError, startError, runDiscovery, messages, online, scanning,
  } = useSyncWizard(props);
  const { body: feedBodyRef, entries: feedEntries, onScroll: handleFeedScroll } =
    useFeed(stage === "syncing" || stage === "done" ? progress : null);
  const { value: pct, animate } = status;
  const { ref: orbitRef, moving } = useOrbitVisibility(animate);
  const isDone = stage === "done";
  const hasSyncError = status.phase === "error";
  const stopped = !status.running && !isDone;
  const failures = isDone ? syncFailures(progress?.report).length : 0;
  const invalidReport = isDone && !!progress?.report && !validIndexReport(progress.report);
  const doneColor = failures || invalidReport ? "var(--amber)" : "var(--green)";
  const ringColor = isDone ? doneColor : hasSyncError ? "var(--red)" : "var(--accent)";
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
      panelClassName="sg-wizard-panel"
      bodyStyle={{ gap: 16 }}
      footerStyle={{ justifyContent: "space-between", flexWrap: "wrap" }}
      title={
        <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
          <div className="sg-wizard-icon">
            <Sparkles size={16} />
          </div>
          <div>
            <div style={{ fontWeight: 700, fontSize: "var(--text-md)" }}>
              {t.wizard.title}
            </div>
            <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", fontWeight: 400 }}>
              {t.wizard.subtitle}
            </div>
          </div>
        </div>
      }
      footer={
        <>
          {stage === "select" && (
            <>
              <span role="status" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {formatCounts(t.wizard.summarySelected, {
                  sources: selectedSummary.count,
                  sessions: selectedSummary.sessions,
                  size: formatBytes(selectedSummary.bytes),
                })}
              </span>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" className="btn" disabled={starting} onClick={onClose}>
                  {t.wizard.skipBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-primary sg-glow-btn"
                  disabled={!canStart}
                  onClick={() => void handleStartSync()}
                >
                  <Play size={13} />
                  {t.wizard.startSyncBtn}
                </button>
              </div>
            </>
          )}

          {stage === "discovering" && (
            <>
              <span />
              <button type="button" className="btn" onClick={onClose}>
                {t.wizard.skipBtn}
              </button>
            </>
          )}

          {stage === "syncing" && (
            <>
              <span />
              <div style={{ display: "flex", gap: 8 }}>
                {stopped && (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void runDiscovery()}
                  >
                    {t.wizard.retrySyncBtn}
                  </button>
                )}
                <button type="button" className="btn btn-primary" disabled={starting} onClick={onClose}>
                  {stopped ? t.wizard.enterConsoleBtn : t.wizard.runInBgBtn}
                </button>
              </div>
            </>
          )}

          {stage === "done" && (
            <>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => void runDiscovery()}
              >
                <RefreshCw size={12} />
                {t.wizard.resyncBtn}
              </button>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" className="btn" disabled={starting} onClick={onClose}>
                  {t.wizard.enterConsoleBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-primary sg-glow-btn"
                  disabled={starting}
                  onClick={onOpenSearch}
                >
                  <Search size={13} />
                  {t.wizard.openSearchBtn}
                </button>
              </div>
            </>
          )}
        </>
      }
    >
      <SyncAlerts online={online} setupError={props.setupError} pollError={props.pollError}
        onRetrySetup={props.onRetrySetup} onRetrySync={stage === "syncing" ? runDiscovery : undefined} />
      {stage === "discovering" && (
            <div className="sg-radar-stage" role="status" aria-live="polite">
              <div className="sg-radar-rings" aria-hidden="true">
                <span className="sg-radar-ring r1" />
                <span className="sg-radar-ring r2" />
                <span className="sg-radar-ring r3" />
                <div className="sg-radar-core">
                  <Radar size={26} />
                </div>
              </div>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                {t.wizard.discoveringTitle}
              </div>
              <div style={{ maxWidth: 460, fontSize: "var(--text-sm)", color: "var(--text-muted)", textAlign: "center" }}>
                {t.wizard.discoveringDesc}
              </div>
            </div>
          )}

          {stage === "select" && (
            <>
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 10,
                  flexWrap: "wrap",
                }}
              >
                <div>
                  <div role="status" aria-live="polite" style={{ fontWeight: 650 }}>{t.wizard.selectTitle}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.wizard.selectDesc}
                  </div>
                </div>
                <div style={{ display: "flex", gap: 6 }}>
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={starting || !discovered.some((s) => s.available)}
                    onClick={() =>
                      setSelectedSources(
                        discovered.filter((s) => s.available).map((s) => s.source)
                      )
                    }
                  >
                    {t.wizard.selectAll}
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={starting}
                    onClick={() => setSelectedSources([])}
                  >
                    {t.wizard.clearAll}
                  </button>
                </div>
              </div>

              {(discoverError || startError) && (
                <div role="alert" style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>
                  {discoverError || startError}
                  {online && discoverError && (
                    <button type="button" className="btn" onClick={runDiscovery}>{messages.rescan}</button>
                  )}
                </div>
              )}

              {online && !discoverError && !discovered.some(row => row.available) && (
                <div role="status">
                  {messages.empty}{" "}
                  <button type="button" className="btn" disabled={scanning || starting} onClick={runDiscovery}>
                    {messages.rescan}
                  </button>
                </div>
              )}
              <div className="sg-source-grid" role="group" aria-label={t.wizard.selectTitle}>
                {discovered.map((src) => {
                  const disabled = !src.available || starting;
                  const checked =
                    src.available && selectedSources.includes(src.source);
                  const accentColor = SOURCE_COLOR[normalizeSessionGraphSource(src.source)] ?? "var(--accent)";
                  return (
                    <button
                      key={src.source}
                      type="button"
                      disabled={disabled}
                      aria-disabled={disabled}
                      className={`sg-source-card ${checked ? "checked" : ""}${disabled ? " disabled" : ""}`}
                      onClick={() => {
                        if (!disabled) toggleSource(src.source);
                      }}
                      aria-pressed={checked}
                    >
                      <div className="sg-source-card-head">
                        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                          <span
                            className="sg-source-dot"
                            style={{ background: accentColor }}
                          />
                          <span className="sg-source-name" title={src.display_name || src.source}>
                            {src.display_name || src.source}
                          </span>
                        </div>
                        <span className={`pill ${src.available ? "green" : "slate"}`}>
                          {src.available
                            ? t.wizard.availableBadge
                            : t.wizard.unavailableBadge}
                        </span>
                      </div>

                      <div
                        className="mono"
                        title={src.root_path}
                        style={{
                          color: "var(--text-muted)",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          whiteSpace: "nowrap",
                        }}
                      >
                        {src.root_path}
                      </div>

                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          fontSize: "var(--text-xs)",
                          color: "var(--text-secondary)",
                        }}
                      >
                        <span>
                          {formatCounts(t.wizard.sessionsCount, { count: src.session_count })}
                        </span>
                        <span className="mono">{formatBytes(src.total_bytes)}</span>
                      </div>

                      {!!src.workspaces_sample?.length && (
                        <div className="sg-workspace-pills">
                          {src.workspaces_sample.slice(0, 3).map((ws) => {
                            const label = ws.split(/[/\\]/).filter(Boolean).pop() || ws;
                            return (
                              <span key={ws} className="pill slate mono" title={ws}>
                                <FolderGit2 size={10} style={{ flexShrink: 0 }} />
                                <span className="sg-workspace-pill-text">{label}</span>
                              </span>
                            );
                          })}
                        </div>
                      )}
                    </button>
                  );
                })}
              </div>

              <div className="sg-zero-bar">
                <ShieldCheck size={15} style={{ color: "var(--green)", flexShrink: 0 }} />
                <span>{t.wizard.zeroInterferenceBadge}</span>
              </div>
            </>
          )}

          {(stage === "syncing" || stage === "done") && (
            <>
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 8,
                  flexWrap: "wrap",
                }}
              >
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  {failures || invalidReport || hasSyncError ? (
                    <TriangleAlert aria-hidden size={18} style={{ color: ringColor }} />
                  ) : isDone ? (
                    <CheckCircle2 size={18} style={{ color: "var(--green)" }} />
                  ) : (
                    <RefreshCw size={16} className={animate ? "spin" : undefined} style={{ color: "var(--accent)" }} />
                  )}
                  <div role="status" aria-live="polite" style={{ overflowWrap: "anywhere" }}>
                    <div style={{ fontWeight: 650, color: failures ? doneColor : undefined }}>
                      {invalidReport ? messages.invalidReport : failures === 1 ? messages.partialOne : failures ? fmt(messages.partial, { count: failures }) : isDone ? t.wizard.doneTitle :
                        hasSyncError ? messages.failed : status.phase === "cancelled" ? messages.cancelled : stopped ? messages.stopped : t.wizard.syncingTitle}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {fmt(t.wizard.syncingSubtitle, { phase: phaseLabel })}
                      {progress?.current_workspace ? ` · ${progress.current_workspace}` : ""}
                    </div>
                  </div>
                </div>
                <span className={`pill ${failures || invalidReport ? "amber" : isDone ? "green" : hasSyncError ? "red" : stopped ? "slate" : "accent"}`}
                  role="progressbar" aria-label={t.wizard.syncingTitle}
                  aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct ?? undefined}>
                  {pctLabel}
                </span>
              </div>

              {hasSyncError && (
                <div role="alert" style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>
                  {status.error || messages.failed}
                </div>
              )}

              {/* Animated Orbital Constellation SVG Graph + Ring Particles */}
              <div className="sg-orbit-wrap">
                <div className="sg-orbit-stage" ref={orbitRef}
                  style={{ aspectRatio: `${orbit.width} / ${orbit.height}`, maxWidth: compactOrbit ? "100%" : undefined }}>
                  <svg
                    viewBox={orbit.viewBox}
                    className="sg-orbit-svg"
                    role="img"
                    aria-label={t.wizard.syncingTitle}
                  >
                    <defs>
                      <radialGradient id="sgCoreGlow" cx="50%" cy="50%" r="50%">
                        <stop
                          offset="0%"
                          stopColor={ringColor}
                          stopOpacity="0.34"
                        />
                        <stop
                          offset="100%"
                          stopColor={ringColor}
                          stopOpacity="0"
                        />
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
                      <ellipse key={rx} rx={rx} ry={ry} fill="none" stroke={ringColor}
                        strokeOpacity="0.28" strokeDasharray="2 6" />
                    ))}

                    {activePerSource.map((sp, idx) => {
                      const pos = orbit.nodes[idx];
                      const midY = pos.y / 2 - (pos.y < 0 ? 16 : -16);
                      const pathD = `M ${pos.x} ${pos.y} Q ${pos.x / 2} ${midY} 0 0`;
                      const pathId = `sg-conduit-${sp.source}`;
                      const isSourceDone = sourceProgress(sp, isDone).done;
                      const isSourceActive = status.running && !isSourceDone &&
                        (sp.status === "parsing" || sp.status === "scanning");
                      const color = isSourceDone
                        ? doneColor
                        : isSourceActive
                          ? SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--accent)"
                          : "var(--border-strong)";

                      return (
                        <g key={sp.source}>
                          <path
                            id={pathId}
                            d={pathD}
                            fill="none"
                            stroke={color}
                            strokeWidth={isSourceActive || isSourceDone ? 2.2 : 1.3}
                            strokeOpacity={isSourceActive || isSourceDone ? 0.85 : 0.45}
                            strokeDasharray={isSourceActive ? "6 6" : isSourceDone ? undefined : "3 5"}
                            className={moving && isSourceActive ? "sg-conduit-active" : undefined}
                          />
                          {moving && isSourceActive && (
                            <circle r="3.6" fill={color}>
                              <animateMotion
                                dur="1.3s"
                                repeatCount="indefinite"
                                path={pathD}
                              />
                            </circle>
                          )}
                        </g>
                      );
                    })}

                    {/* Central Flock Core Hub */}
                    <g>
                      <circle
                        r={ringRadius + 9}
                        fill="none"
                        stroke={ringColor}
                        strokeOpacity="0.28"
                        strokeWidth="1.2"
                        strokeDasharray="3 6"
                        className={moving ? "sg-ring-orbit-halo" : undefined}
                      />
                      <circle
                        r={ringRadius}
                        fill="var(--bg-surface)"
                        stroke="var(--border-subtle)"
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
                        style={{ transition: moving ? "stroke-dashoffset 220ms ease, stroke 240ms ease" : "none" }}
                      />
                      <text
                        textAnchor="middle"
                        dy="-2"
                        fill="var(--text-primary)"
                        fontSize="15"
                        fontWeight="700"
                        className="mono"
                      >
                        {pctLabel}
                      </text>
                      <text
                        textAnchor="middle"
                        dy="14"
                        fill="var(--text-muted)"
                        fontSize="9.5"
                        fontWeight="600"
                      >
                        SessionGraph
                      </text>
                    </g>

                    {/* Radial Source Nodes */}
                    {activePerSource.map((sp, idx) => {
                      const pos = orbit.nodes[idx];
                      const isSourceDone = sourceProgress(sp, isDone).done;
                      const isSourceActive = status.running && !isSourceDone &&
                        (sp.status === "parsing" || sp.status === "scanning");
                      const nodeColor = isSourceDone
                        ? doneColor
                        : SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--accent)";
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
                            fill="var(--bg-surface)"
                            stroke={isSourceActive || isSourceDone ? nodeColor : "var(--border-strong)"}
                            strokeWidth={isSourceActive ? 2 : 1.2}
                          />
                          <circle cx={dotX} cy="0" r={compactOrbit ? 3.8 : 4.5} fill={nodeColor} />
                          <text
                            x={textX}
                            y={compactOrbit ? "-1.5" : "-2"}
                            fill="var(--text-primary)"
                            fontSize={compactOrbit ? "9.5" : "10.5"}
                            fontWeight="650"
                          >
                            {label}
                          </text>
                          <text
                            x={textX}
                            y={compactOrbit ? "9.5" : "11"}
                            fill="var(--text-muted)"
                            fontSize={compactOrbit ? "8.2" : "9"}
                            className="mono"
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
              <div className="sg-telemetry-grid">
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricProcessed}</span>
                  <span className="sg-telemetry-val mono">
                    {processed} / {total}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricEntries}</span>
                  <span className="sg-telemetry-val mono">
                    {entries?.toLocaleString(resolvedLocale) ?? "—"}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricThroughput}</span>
                  <span className="sg-telemetry-val mono">
                    {rate == null ? "—" : fmt(t.wizard.unitSessPerSec, { rate })}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricElapsed}</span>
                  <span className="sg-telemetry-val mono">{duration}</span>
                </div>
              </div>

              {/* Per-Source Progress Bars */}
              <div className="sg-per-source-list">
                {activePerSource.map((sp) => {
                  const { done, value: ratio, status: sourceStatus } = sourceProgress(sp, isDone);
                  const statusLabel = t.wizard.sourceStatus[sourceStatus] ?? sourceStatus;
                  const counts = `${sp.processed}/${sp.discovered} · ${sp.entries?.toLocaleString(resolvedLocale) ?? "—"}`;
                  return (
                    <div key={sp.source} className="sg-per-source-row">
                      <div className="sg-per-source-top">
                        <span title={sp.source} style={{ fontWeight: 600, overflow: "hidden", textOverflow: "ellipsis" }}>
                          {SOURCE_SHORT[normalizeSessionGraphSource(sp.source)] ?? sp.source}
                        </span>
                        <span
                          className="mono"
                          title={counts}
                          style={{
                            color: "var(--text-muted)",
                            whiteSpace: "nowrap",
                            overflow: "hidden",
                            textOverflow: "ellipsis",
                          }}
                        >
                          {counts}
                        </span>
                        <span style={{ flexShrink: 0, color: done ? doneColor : "var(--text-secondary)" }}>
                          {statusLabel}{ratio !== null && ` · ${ratio}%`}
                        </span>
                      </div>
                      <div className="sg-progress-track" role="progressbar" aria-label={sp.source}
                        aria-valuemin={0} aria-valuemax={100} aria-valuenow={ratio ?? undefined}>
                        <div
                          className="sg-progress-fill"
                          style={{
                            width: `${ratio ?? 0}%`,
                            transition: animate ? undefined : "none",
                            background:
                              done
                                ? doneColor
                                : SOURCE_COLOR[normalizeSessionGraphSource(sp.source)] ?? "var(--accent)",
                          }}
                        />
                      </div>
                    </div>
                  );
                })}
              </div>

              {/* Live Terminal Feed */}
              <div className="sg-live-feed">
                <div className="sg-live-feed-head">
                  <Terminal size={12} />
                  <span>{t.wizard.liveFeedTitle}</span>
                  {status.running && (
                    <span className="sg-live-pill">
                      {animate && <span className="sg-live-dot" />}
                      {t.wizard.liveFeedLive}
                    </span>
                  )}
                  {feedEntries.length > 0 && (
                    <span className="sg-live-count mono">{feedEntries.length}</span>
                  )}
                </div>
                <div
                  ref={feedBodyRef}
                  className="sg-live-feed-body mono"
                  role="region" aria-label={t.wizard.liveFeedTitle} tabIndex={0}
                  onScroll={handleFeedScroll}
                >
                  {feedEntries.length > 0 ? (
                    feedEntries.map((entry) => {
                      const { tag, rest } = splitFeedLine(entry.text);
                      return (
                        <div key={entry.seq} className="sg-feed-line">
                          {tag ? (
                            <>
                              <span
                                className="sg-feed-tag"
                                style={{ color: getFeedTagColor(tag) }}
                              >
                                [{tag}]
                              </span>
                              <span className="sg-feed-text">{rest}</span>
                            </>
                          ) : (
                            <span className="sg-feed-text">{entry.text}</span>
                          )}
                        </div>
                      );
                    })
                  ) : (
                    <div className="sg-feed-empty">
                      {t.wizard.liveFeedEmpty}
                    </div>
                  )}
                  {status.running && (
                    <div className="sg-feed-active-line">
                      {animate && <span className="sg-feed-cursor" aria-hidden="true" />}
                      <span className="sg-feed-text">
                        {phaseKey === "writing" ? t.wizard.liveFeedWritingHint : phaseLabel}
                      </span>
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
