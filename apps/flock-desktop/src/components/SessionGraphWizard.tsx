import React, { useEffect, useMemo, useRef, useState } from "react";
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
} from "lucide-react";
import { api, formatBytes } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { ModalDialog } from "./ui/Dialog";
import { SessionGraphRingParticles } from "./SessionGraphRingParticles";
import type {
  SessionGraphProgressPayload,
  SessionGraphSetupResponse,
  SessionGraphSourceDiscovery,
  SessionGraphSourceProgress,
} from "../types";

interface SessionGraphWizardProps {
  isOpen: boolean;
  initialSetup: SessionGraphSetupResponse | null;
  syncing: boolean;
  progress: SessionGraphProgressPayload | null;
  onClose: () => void;
  onOpenSearch: () => void;
  onSyncStarted: (runId: string) => void;
}

type WizardStage = "discovering" | "select" | "syncing" | "done";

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
  flock_rooms: "Rooms",
};

const ORBIT_CENTER_X = 260;
const ORBIT_CENTER_Y = 124;
const ORBIT_RADIUS_X = 186;
const ORBIT_RADIUS_Y = 100;

function computeOrbitCoords(count: number): Array<{ x: number; y: number }> {
  if (count <= 0) return [];
  return Array.from({ length: count }, (_, idx) => {
    const angle = -Math.PI / 2 + (idx / count) * Math.PI * 2;
    return {
      x: Math.round(ORBIT_CENTER_X + ORBIT_RADIUS_X * Math.cos(angle)),
      y: Math.round(ORBIT_CENTER_Y + ORBIT_RADIUS_Y * Math.sin(angle)),
    };
  });
}

interface FeedEntry {
  seq: number;
  text: string;
}

function extractNewItems(seenTail: string[], incoming: string[]): string[] {
  if (incoming.length === 0) return [];
  const maxOverlap = Math.min(seenTail.length, incoming.length);
  let overlap = 0;
  for (let len = maxOverlap; len >= 1; len--) {
    let matches = true;
    const offset = seenTail.length - len;
    for (let i = 0; i < len; i++) {
      if (seenTail[offset + i] !== incoming[i]) {
        matches = false;
        break;
      }
    }
    if (matches) {
      overlap = len;
      break;
    }
  }
  return incoming.slice(overlap);
}

function getFeedTagColor(tag: string): string {
  if (tag === "sqlite") return "var(--green)";
  if (tag === "scan") return "var(--blue)";
  return SOURCE_COLOR[tag] ?? "var(--accent)";
}

function splitFeedLine(line: string): { tag: string | null; rest: string } {
  const match = line.match(/^\[([^\]]+)\]\s*(.*)$/);
  if (!match) return { tag: null, rest: line };
  return { tag: match[1], rest: match[2] };
}

function computeProgressPct(progress: SessionGraphProgressPayload | null): number {
  if (!progress) return 0;
  if (progress.phase === "done") return 100;
  if (progress.phase === "writing") {
    if (typeof progress.phase_progress === "number") {
      const clamped = Math.max(0, Math.min(100, progress.phase_progress));
      return 92 + Math.round((clamped / 100) * 7);
    }
    return 95;
  }
  if (progress.total_sessions <= 0) {
    return progress.phase === "discovering" ? 12 : 20;
  }
  const ratio = progress.processed_sessions / progress.total_sessions;
  return Math.max(8, Math.min(91, Math.round(ratio * 83) + 8));
}

export const SessionGraphWizard: React.FC<SessionGraphWizardProps> = ({
  isOpen,
  initialSetup,
  syncing,
  progress,
  onClose,
  onOpenSearch,
  onSyncStarted,
}) => {
  const { t } = usePreferences();

  const [stage, setStage] = useState<WizardStage>("discovering");
  const [discovered, setDiscovered] = useState<SessionGraphSourceDiscovery[]>([]);
  const [selectedSources, setSelectedSources] = useState<string[]>([]);
  const [discoverError, setDiscoverError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<string | null>(null);
  const [feedEntries, setFeedEntries] = useState<FeedEntry[]>([]);
  const feedBodyRef = useRef<HTMLDivElement | null>(null);
  const pinnedToBottomRef = useRef(true);
  const programmaticScrollRef = useRef(false);
  const seenTailRef = useRef<string[]>([]);
  const pendingQueueRef = useRef<string[]>([]);
  const scrollRafRef = useRef<number>(0);
  const lastRunIdRef = useRef<string | null>(null);
  const seqRef = useRef(0);
  const isDoneProgress = stage === "done" || progress?.phase === "done";

  const runDiscovery = async () => {
    setStage("discovering");
    setDiscoverError(null);
    const startedAt = Date.now();
    try {
      const list = await api.discoverSessionGraph();
      const elapsed = Date.now() - startedAt;
      if (elapsed < 450) {
        await new Promise((r) => setTimeout(r, 450 - elapsed));
      }
      setDiscovered(list);
      if (initialSetup?.initialized && initialSetup.enabled_sources.length > 0) {
        const availableSet = new Set(
          list.filter((s) => s.available).map((s) => s.source)
        );
        setSelectedSources(
          initialSetup.enabled_sources.filter((id) => availableSet.has(id))
        );
      } else {
        setSelectedSources(
          list
            .filter(
              (s) =>
                s.available &&
                (s.session_count > 0 || s.source === "flock_rooms")
            )
            .map((s) => s.source)
        );
      }
      setStage("select");
    } catch (err) {
      setDiscoverError(err instanceof Error ? err.message : String(err));
      setStage("select");
    }
  };

  useEffect(() => {
    if (!isOpen) return;
    if (syncing) {
      setStage("syncing");
      return;
    }
    void runDiscovery();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isOpen]);

  useEffect(() => {
    if (!isOpen) return;
    if (progress?.phase === "done" && stage === "syncing") {
      setStage("done");
    }
  }, [isOpen, progress?.phase, stage]);

  useEffect(() => {
    if (!progress) return;
    const runChanged =
      Boolean(progress.run_id) && lastRunIdRef.current !== progress.run_id;
    if (runChanged) {
      lastRunIdRef.current = progress.run_id;
      seenTailRef.current = [];
      pendingQueueRef.current = [];
      pinnedToBottomRef.current = true;
      setFeedEntries([]);
    }
    const incoming = progress.recent_items ?? [];
    const added = extractNewItems(
      runChanged ? [] : seenTailRef.current,
      incoming
    );
    seenTailRef.current = incoming.slice(-32);
    if (added.length === 0) return;

    const reducedMotion =
      window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches ?? false;
    if (reducedMotion) {
      setFeedEntries((prev) =>
        [
          ...(runChanged ? [] : prev),
          ...added.map((text) => ({ seq: ++seqRef.current, text })),
        ].slice(-60)
      );
      return;
    }

    pendingQueueRef.current.push(...added);
    if (pendingQueueRef.current.length > 48) {
      pendingQueueRef.current = pendingQueueRef.current.slice(-48);
    }
  }, [progress?.run_id, progress?.recent_items]);

  useEffect(() => {
    if (!isOpen || (stage !== "syncing" && stage !== "done")) return;
    let timerId = 0;
    let cancelled = false;

    const scheduleNext = () => {
      if (cancelled) return;
      if (pendingQueueRef.current.length > 0) {
        const nextLine = pendingQueueRef.current.shift()!;
        setFeedEntries((prev) =>
          [...prev, { seq: ++seqRef.current, text: nextLine }].slice(-60)
        );
      }
      const rem = pendingQueueRef.current.length;
      if (isDoneProgress && rem === 0) {
        return;
      }
      const delay = isDoneProgress
        ? 18
        : rem > 16
          ? 24
          : rem > 6
            ? 42
            : rem > 2
              ? 62
              : rem > 0
                ? 85
                : 50;
      timerId = window.setTimeout(scheduleNext, delay);
    };

    timerId = window.setTimeout(scheduleNext, 16);
    return () => {
      cancelled = true;
      window.clearTimeout(timerId);
    };
  }, [isOpen, stage, isDoneProgress]);

  useEffect(() => {
    if (!isOpen || !pinnedToBottomRef.current) return;
    const el = feedBodyRef.current;
    if (!el) return;

    if (scrollRafRef.current) {
      window.cancelAnimationFrame(scrollRafRef.current);
      scrollRafRef.current = 0;
    }

    const reducedMotion =
      window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches ?? false;
    if (reducedMotion) {
      programmaticScrollRef.current = true;
      el.scrollTop = Math.max(0, el.scrollHeight - el.clientHeight);
      const clearRaf = window.requestAnimationFrame(() => {
        programmaticScrollRef.current = false;
      });
      return () => {
        window.cancelAnimationFrame(clearRaf);
        programmaticScrollRef.current = false;
      };
    }

    let lastTs = performance.now();
    let clearRaf = 0;
    const step = (now: number) => {
      const dt = Math.min(0.05, Math.max(0.004, (now - lastTs) / 1000));
      lastTs = now;
      const target = Math.max(0, el.scrollHeight - el.clientHeight);
      const diff = target - el.scrollTop;
      programmaticScrollRef.current = true;
      if (Math.abs(diff) <= 0.6) {
        el.scrollTop = target;
        scrollRafRef.current = 0;
        clearRaf = window.requestAnimationFrame(() => {
          programmaticScrollRef.current = false;
        });
        return;
      }
      el.scrollTop += diff * (1 - Math.exp(-16 * dt));
      scrollRafRef.current = window.requestAnimationFrame(step);
    };

    scrollRafRef.current = window.requestAnimationFrame(step);
    return () => {
      if (scrollRafRef.current) {
        window.cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = 0;
      }
      if (clearRaf) {
        window.cancelAnimationFrame(clearRaf);
      }
      programmaticScrollRef.current = false;
    };
  }, [isOpen, feedEntries, progress?.phase]);

  const handleFeedScroll = () => {
    if (programmaticScrollRef.current) return;
    const el = feedBodyRef.current;
    if (!el) return;
    pinnedToBottomRef.current =
      el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
  };

  const selectedSummary = useMemo(() => {
    const set = new Set(selectedSources);
    let sessions = 0;
    let bytes = 0;
    for (const item of discovered) {
      if (set.has(item.source)) {
        sessions += item.session_count;
        bytes += item.total_bytes;
      }
    }
    return { count: selectedSources.length, sessions, bytes };
  }, [discovered, selectedSources]);

  const toggleSource = (src: string) => {
    const item = discovered.find((s) => s.source === src);
    if (!item?.available) return;
    setSelectedSources((prev) =>
      prev.includes(src) ? prev.filter((s) => s !== src) : [...prev, src]
    );
  };

  const handleStartSync = async () => {
    if (selectedSources.length === 0 || starting) return;
    setStarting(true);
    setStartError(null);
    try {
      const res = await api.startSessionGraphSync({
        sources: selectedSources,
        force: Boolean(initialSetup?.initialized),
        save_setup: true,
      });
      seenTailRef.current = [];
      pendingQueueRef.current = [];
      setFeedEntries([]);
      lastRunIdRef.current = res.run_id;
      pinnedToBottomRef.current = true;
      setStage("syncing");
      onSyncStarted(res.run_id);
    } catch (err) {
      setStartError(err instanceof Error ? err.message : String(err));
    } finally {
      setStarting(false);
    }
  };

  if (!isOpen) return null;

  const pct = computeProgressPct(progress);
  const isDone = stage === "done" || progress?.phase === "done";
  const hasSyncError = progress?.phase === "error" || Boolean(progress?.error);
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

  const elapsedSecs = ((progress?.elapsed_ms ?? 0) / 1000).toFixed(1);
  const rate =
    progress && progress.elapsed_ms > 200
      ? (progress.processed_sessions / (progress.elapsed_ms / 1000)).toFixed(1)
      : "0.0";

  const report = progress?.report;
  const doneSessions =
    report?.sessions ?? progress?.processed_sessions ?? progress?.total_sessions ?? 0;
  const doneEntries = report?.entries ?? progress?.entries_indexed ?? 0;
  const doneWorkspaces = report?.workspaces ?? 0;
  const doneElapsed = `${(((report?.elapsedMs ?? progress?.elapsed_ms ?? 0) as number) / 1000).toFixed(1)}s`;

  const phaseKey = progress?.phase ?? "discovering";
  const phaseLabel = t.wizard.phaseLabels[phaseKey] ?? phaseKey;

  const ringRadius = 40;
  const ringCircumference = 2 * Math.PI * ringRadius;
  const ringOffset = ringCircumference * (1 - pct / 100);
  const orbitCoords = computeOrbitCoords(activePerSource.length);
  const compactOrbit = activePerSource.length > 8;

  return (
    <ModalDialog
      open={isOpen}
      onOpenChange={(open) => {
        if (!open && !syncing) onClose();
      }}
      disableClose={syncing}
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
              <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {fmt(t.wizard.summarySelected, {
                  sources: selectedSummary.count,
                  sessions: selectedSummary.sessions,
                  size: formatBytes(selectedSummary.bytes),
                })}
              </span>
              <div style={{ display: "flex", gap: 8 }}>
                <button type="button" className="btn" onClick={onClose}>
                  {t.wizard.skipBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-primary sg-glow-btn"
                  disabled={selectedSources.length === 0 || starting}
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
                {hasSyncError && (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void runDiscovery()}
                  >
                    {t.wizard.retrySyncBtn}
                  </button>
                )}
                <button type="button" className="btn btn-primary" onClick={onClose}>
                  {t.wizard.runInBgBtn}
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
                <button type="button" className="btn" onClick={onClose}>
                  {t.wizard.enterConsoleBtn}
                </button>
                <button
                  type="button"
                  className="btn btn-primary sg-glow-btn"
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
      {stage === "discovering" && (
            <div className="sg-radar-stage">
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
                  <div style={{ fontWeight: 650 }}>{t.wizard.selectTitle}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.wizard.selectDesc}
                  </div>
                </div>
                <div style={{ display: "flex", gap: 6 }}>
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!discovered.some((s) => s.available)}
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
                    onClick={() => setSelectedSources([])}
                  >
                    {t.wizard.clearAll}
                  </button>
                </div>
              </div>

              {(discoverError || startError) && (
                <div style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>
                  {discoverError || startError}
                </div>
              )}

              <div className="sg-source-grid">
                {discovered.map((src) => {
                  const disabled = !src.available;
                  const checked =
                    src.available && selectedSources.includes(src.source);
                  const accentColor = SOURCE_COLOR[src.source] ?? "var(--accent)";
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
                          <span style={{ fontWeight: 650 }}>{src.display_name}</span>
                        </div>
                        <span className={`pill ${src.available ? "green" : "slate"}`}>
                          {src.available
                            ? t.wizard.availableBadge
                            : t.wizard.unavailableBadge}
                        </span>
                      </div>

                      <div
                        className="mono"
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
                          {fmt(t.wizard.sessionsCount, { count: src.session_count })}
                        </span>
                        <span className="mono">{formatBytes(src.total_bytes)}</span>
                      </div>

                      {src.workspaces_sample.length > 0 && (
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
                  {isDone ? (
                    <CheckCircle2 size={18} style={{ color: "var(--green)" }} />
                  ) : (
                    <RefreshCw size={16} className="spin" style={{ color: "var(--accent)" }} />
                  )}
                  <div>
                    <div style={{ fontWeight: 650 }}>
                      {isDone ? t.wizard.doneTitle : t.wizard.syncingTitle}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {fmt(t.wizard.syncingSubtitle, { phase: phaseLabel })}
                      {progress?.current_workspace ? ` · ${progress.current_workspace}` : ""}
                    </div>
                  </div>
                </div>
                <span className={`pill ${isDone ? "green" : hasSyncError ? "red" : "accent"}`}>
                  {pct}%
                </span>
              </div>

              {hasSyncError && (
                <div style={{ color: "var(--red)", fontSize: "var(--text-sm)" }}>
                  {progress?.error}
                </div>
              )}

              {/* Animated Orbital Constellation SVG Graph + Ring Particles */}
              <div className="sg-orbit-wrap">
                <div className="sg-orbit-stage">
                  <svg
                    viewBox="0 0 520 240"
                    className="sg-orbit-svg"
                    role="img"
                    aria-label={t.wizard.syncingTitle}
                  >
                    <defs>
                      <radialGradient id="sgCoreGlow" cx="50%" cy="50%" r="50%">
                        <stop
                          offset="0%"
                          stopColor={isDone ? "var(--green)" : "var(--accent)"}
                          stopOpacity="0.34"
                        />
                        <stop
                          offset="100%"
                          stopColor={isDone ? "var(--green)" : "var(--accent)"}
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

                    <circle cx="260" cy="124" r="82" fill="url(#sgCoreGlow)" />

                    {activePerSource.map((sp, idx) => {
                      const pos = orbitCoords[idx];
                      const cx = ORBIT_CENTER_X;
                      const cy = ORBIT_CENTER_Y;
                      const midX = (pos.x + cx) / 2;
                      const midY = (pos.y + cy) / 2 - (pos.y < cy ? 16 : -16);
                      const pathD = `M ${pos.x} ${pos.y} Q ${midX} ${midY} ${cx} ${cy}`;
                      const pathId = `sg-conduit-${sp.source}`;
                      const isSourceActive =
                        sp.status === "parsing" || sp.status === "scanning";
                      const isSourceDone = sp.status === "done" || isDone;
                      const color = isSourceDone
                        ? "var(--green)"
                        : isSourceActive
                          ? SOURCE_COLOR[sp.source] ?? "var(--accent)"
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
                            className={isSourceActive ? "sg-conduit-active" : undefined}
                          />
                          {isSourceActive && (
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
                    <g transform="translate(260, 124)">
                      <circle
                        r={ringRadius + 9}
                        fill="none"
                        stroke={isDone ? "var(--green)" : "var(--accent)"}
                        strokeOpacity="0.28"
                        strokeWidth="1.2"
                        strokeDasharray="3 6"
                        className="sg-ring-orbit-halo"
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
                        stroke={isDone ? "var(--green)" : "var(--accent)"}
                        strokeWidth="6"
                        strokeLinecap="round"
                        strokeDasharray={ringCircumference}
                        strokeDashoffset={ringOffset}
                        transform="rotate(-90)"
                        filter="url(#sgRingGlow)"
                        style={{ transition: "stroke-dashoffset 220ms ease, stroke 240ms ease" }}
                      />
                      <text
                        textAnchor="middle"
                        dy="-2"
                        fill="var(--text-primary)"
                        fontSize="15"
                        fontWeight="700"
                        className="mono"
                      >
                        {pct}%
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
                      const pos = orbitCoords[idx];
                      const isSourceActive =
                        sp.status === "parsing" || sp.status === "scanning";
                      const isSourceDone = sp.status === "done" || isDone;
                      const nodeColor = isSourceDone
                        ? "var(--green)"
                        : SOURCE_COLOR[sp.source] ?? "var(--accent)";
                      const label = SOURCE_SHORT[sp.source] ?? sp.source;
                      const countText = `${sp.processed}/${sp.discovered}`;
                      const estTextWidth = compactOrbit
                        ? Math.max(label.length * 5.8, countText.length * 5.4)
                        : Math.max(label.length * 6.8, countText.length * 6.4);
                      const pillW = compactOrbit
                        ? Math.max(88, Math.min(118, Math.ceil(estTextWidth + 32)))
                        : Math.max(110, Math.min(152, Math.ceil(estTextWidth + 42)));
                      const pillH = compactOrbit ? 32 : 38;
                      const halfH = pillH / 2;
                      const halfW = pillW / 2;
                      const dotX = -halfW + (compactOrbit ? 12 : 15);
                      const textX = -halfW + (compactOrbit ? 21 : 26);
                      return (
                        <g key={sp.source} transform={`translate(${pos.x}, ${pos.y})`}>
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
                    pct={pct}
                    isDone={isDone}
                    isError={hasSyncError}
                    active={isOpen && (stage === "syncing" || stage === "done")}
                  />
                </div>
              </div>

              {/* Telemetry Strip */}
              <div className="sg-telemetry-grid">
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricProcessed}</span>
                  <span className="sg-telemetry-val mono">
                    {progress?.processed_sessions ?? 0} / {progress?.total_sessions ?? 0}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricEntries}</span>
                  <span className="sg-telemetry-val mono">
                    {(progress?.entries_indexed ?? 0).toLocaleString()}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricThroughput}</span>
                  <span className="sg-telemetry-val mono">
                    {fmt(t.wizard.unitSessPerSec, { rate })}
                  </span>
                </div>
                <div className="sg-telemetry-card">
                  <span className="sg-telemetry-label">{t.wizard.metricElapsed}</span>
                  <span className="sg-telemetry-val mono">{elapsedSecs}s</span>
                </div>
              </div>

              {/* Per-Source Progress Bars */}
              <div className="sg-per-source-list">
                {activePerSource.map((sp) => {
                  const ratio =
                    sp.discovered > 0
                      ? Math.min(100, Math.round((sp.processed / sp.discovered) * 100))
                      : sp.status === "done" || isDone
                        ? 100
                        : 0;
                  const statusLabel =
                    t.wizard.sourceStatus[sp.status] ?? sp.status;
                  return (
                    <div key={sp.source} className="sg-per-source-row">
                      <div className="sg-per-source-top">
                        <span style={{ fontWeight: 600, flexShrink: 0, whiteSpace: "nowrap" }}>
                          {SOURCE_SHORT[sp.source] ?? sp.source}
                        </span>
                        <span
                          className="mono"
                          style={{
                            color: "var(--text-muted)",
                            whiteSpace: "nowrap",
                            overflow: "hidden",
                            textOverflow: "ellipsis",
                          }}
                        >
                          {sp.processed}/{sp.discovered} · {sp.entries.toLocaleString()} · {statusLabel}
                        </span>
                      </div>
                      <div className="sg-progress-track">
                        <div
                          className="sg-progress-fill"
                          style={{
                            width: `${ratio}%`,
                            background:
                              sp.status === "done" || isDone
                                ? "var(--green)"
                                : SOURCE_COLOR[sp.source] ?? "var(--accent)",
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
                  {!isDone && !hasSyncError && (
                    <span className="sg-live-pill">
                      <span className="sg-live-dot" />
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
                  onScroll={handleFeedScroll}
                  onWheel={(e) => {
                    if (e.deltaY < 0) {
                      pinnedToBottomRef.current = false;
                      if (scrollRafRef.current) {
                        window.cancelAnimationFrame(scrollRafRef.current);
                        scrollRafRef.current = 0;
                      }
                      programmaticScrollRef.current = false;
                    }
                  }}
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
                  {!isDone && !hasSyncError && (
                    <div className="sg-feed-active-line">
                      <span className="sg-feed-cursor" aria-hidden="true" />
                      <span className="sg-feed-text">
                        {phaseKey === "writing" ? t.wizard.liveFeedWritingHint : phaseLabel}
                      </span>
                    </div>
                  )}
                </div>
              </div>

              {isDone && (
                <div className="sg-zero-bar" style={{ borderColor: "var(--green)" }}>
                  <CheckCircle2 size={15} style={{ color: "var(--green)", flexShrink: 0 }} />
                  <span>
                    {fmt(t.wizard.doneSummary, {
                      sessions: doneSessions,
                      entries: doneEntries,
                      workspaces: doneWorkspaces,
                      elapsed: doneElapsed,
                    })}
                  </span>
                </div>
              )}
            </>
          )}
    </ModalDialog>
  );
};
