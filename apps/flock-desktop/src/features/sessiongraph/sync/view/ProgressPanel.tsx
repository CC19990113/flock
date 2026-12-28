import { CheckCircle2, ChevronDown, CircleAlert, Orbit, Terminal, TriangleAlert } from "lucide-react";
import type { CSSProperties, ReactNode } from "react";
import { SessionGraphRingParticles } from "../../../../components/SessionGraphRingParticles";
import { Badge, Button, Collapsible, ProgressBar } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { SessionGraphSourceProgress } from "../../../../types";
import { sourceProgress, validIndexReport, type SyncProgress } from "../model";
import { computeOrbitLayout } from "../model/orbit";
import { syncMetrics } from "./metrics";
import { SyncReport, syncFailures } from "./SyncReport";
import { useFeed } from "./useFeed";
import { useOrbitVisibility, type Wizard } from "./useSyncWizard";
import styles from "./sync.module.css";

const warningAccent = { "--accent": "var(--amber)" } as CSSProperties;

type ProgressProps = { wizard: Pick<Wizard, "status" | "messages" | "progress"> };

function Disclosure({ label, icon, children }: { label: string; icon: ReactNode; children: ReactNode }) {
  return (
    <Collapsible.Root className={styles.disclosure}>
      <Collapsible.Trigger asChild>
        <Button className={styles.trigger} variant="ghost">
          {icon}{label}<ChevronDown aria-hidden size={16} />
        </Button>
      </Collapsible.Trigger>
      <Collapsible.Content>{children}</Collapsible.Content>
    </Collapsible.Root>
  );
}

function OrbitGraphic({ sources, status, partial }: {
  partial: boolean;
  sources: SessionGraphSourceProgress[];
  status: SyncProgress;
}) {
  const { ref, moving } = useOrbitVisibility(status.animate);
  const pct = status.value;
  const layout = computeOrbitLayout(sources, undefined, true);
  const completedColor = partial ? "var(--amber)" : "var(--status-success-fg)";
  return (
    <div className={styles.orbit} ref={ref} aria-hidden="true" data-sync-orbit={moving ? "live" : "static"}
      style={{ aspectRatio: `${layout.width} / ${layout.height}` }}>
      <svg viewBox={layout.viewBox} focusable="false">
        {layout.rings.map(({ rx, ry }) => (
          <ellipse key={rx} rx={rx} ry={ry} fill="none" stroke="var(--border-control)" strokeDasharray="2 6" />
        ))}
        {sources.map((source, index) => {
          const { x, y, title } = layout.nodes[index];
          const active = source.status === "parsing" || source.status === "scanning";
          const done = sourceProgress(source, status.phase === "done").done;
          const path = `M${x},${y} Q0,${y} 0,0`;
          return (
            <g key={source.source} fill={done ? completedColor : "var(--accent)"}>
              <title>{title}</title>
              <path d={path} fill="none" stroke="var(--border-control)" strokeDasharray={active ? undefined : "3 5"} />
              {moving && active && !done && (
                <circle r="3"><animateMotion dur="1.8s" repeatCount="indefinite" path={path} /></circle>
              )}
              <circle cx={x} cy={y} r="13" fill="var(--bg-surface)" stroke="currentColor" />
              <text x={x} y={y + 4} textAnchor="middle" fontSize="12">{index + 1}</text>
            </g>
          );
        })}
        <g>
          <circle r="40" fill="var(--bg-surface)" stroke="var(--border-strong)" strokeWidth="5" />
          {pct !== null && (
            <circle r="40" fill="none" stroke={status.phase === "done" ? completedColor : "var(--accent)"} strokeWidth="5" pathLength="100"
              strokeDasharray={`${pct} 100`} transform="rotate(-90)" />
          )}
          <text textAnchor="middle" y="6" fontSize="18" fontWeight="650" fill="currentColor">
            {pct === null ? "—" : `${pct}%`}
          </text>
        </g>
      </svg>
      <SessionGraphRingParticles viewWidth={layout.width} viewHeight={layout.height} className={styles.canvas} pct={pct ?? 0}
        active={moving} isDone={status.phase === "done"} isError={status.phase === "error"} />
    </div>
  );
}

function SourceActivity({ wizard }: ProgressProps) {
  const { t: { wizard: t } } = usePreferences();
  const { progress, status, messages } = wizard;
  const sources = progress?.per_source ?? [];
  const partial = status.phase === "done" && syncFailures(progress?.report).length > 0;
  return (
    <div className={styles.details}>
      <OrbitGraphic sources={sources} status={status} partial={partial} />
      <ol className={styles.legend} style={partial ? warningAccent : undefined}>
        {sources.map(source => {
          const { done, value, status: sourceStatus } = sourceProgress(source, status.phase === "done");
          const label = t.sourceStatus[sourceStatus] ?? sourceStatus;
          return (
            <li key={source.source}>
              <div className={styles.row}>
                <strong>{source.source}</strong>
                <Badge tone={partial ? "warning" : done ? "success" : "neutral"}>{label}</Badge>
              </div>
              <span className={styles.secondary}>{fmt(messages.sourceStats, {
                processed: source.processed, total: source.discovered || "—", entries: source.entries,
              })}</span>
              <ProgressBar aria-label={source.source} value={value} />
            </li>
          );
        })}
      </ol>
    </div>
  );
}

function ActivityLog({ wizard }: ProgressProps) {
  const { t: { wizard: t } } = usePreferences();
  const { progress, messages, status } = wizard;
  const feed = useFeed(progress);
  return (
    <div className={styles.details}>
      <div role="region" aria-label={t.liveFeedTitle} className={styles.log} tabIndex={0}
        ref={feed.body} onScroll={feed.onScroll}>
        {feed.entries.length ? feed.entries.map(entry => <div key={entry.seq}>{entry.text}</div>)
          : status.running ? t.liveFeedEmpty : messages.recent}
      </div>
      {feed.paused && <Button onClick={feed.follow}>{messages.follow}</Button>}
    </div>
  );
}

export function ProgressPanel({ wizard }: ProgressProps) {
  const { t: { wizard: t }, resolvedLocale } = usePreferences();
  const { status, messages, progress } = wizard;
  const { phase, value, running, animate } = status;
  const done = phase === "done";
  const failed = phase === "error";
  const stopped = !running && !done && !failed;
  const invalidReport = done && !!progress?.report && !validIndexReport(progress.report);
  const failures = done ? syncFailures(progress?.report).length : 0;
  const warning = failures > 0 || invalidReport;
  const phaseName = phase ? t.phaseLabels[phase] ?? phase : messages.waiting;
  const { duration, processed, total, entries, rate } = syncMetrics(progress);
  const detail = [progress?.current_source, progress?.current_workspace].filter(Boolean).join(" · ");
  const count = progress?.per_source?.length ?? 0;

  return (
    <div className={styles.stack} data-animate={animate} data-sync-phase={phase ?? "waiting"}>
      <div className={styles.row}>
        <div className={styles.phase} role="status" aria-live="polite" style={warning ? { color: "var(--amber)" } : undefined}>
          {warning ? <TriangleAlert size={18} aria-hidden /> : failed ? <CircleAlert size={18} aria-hidden />
            : done ? <CheckCircle2 size={18} aria-hidden /> : null}
          {invalidReport ? messages.invalidReport : failures === 1 ? messages.partialOne : failures ? fmt(messages.partial, { count: failures }) : done ? t.doneTitle :
            failed ? messages.failed : phase === "cancelled" ? messages.cancelled : stopped ? messages.stopped : fmt(t.syncingSubtitle, { phase: phaseName })}
        </div>
        {value !== null && <strong className={styles.percent} style={warning ? { color: "var(--amber)" } : undefined}>{value}%</strong>}
      </div>
      {failed ? (
        <div role="alert" className={styles.error}>
          {status.error || messages.failed}
        </div>
      ) : !stopped && <div style={warning ? warningAccent : undefined}>
        <ProgressBar aria-label={t.syncingTitle} value={value} />
      </div>}
      {detail && <span className={styles.path}>{detail}</span>}
      {status.terminal && progress && <SyncReport progress={progress} />}
      {progress && (
        <dl className={styles.metrics}>
          <div><dt>{t.metricProcessed}</dt><dd>{processed} / {total}</dd></div>
          <div><dt>{t.metricEntries}</dt><dd>{entries?.toLocaleString(resolvedLocale) ?? "—"}</dd></div>
          <div><dt>{t.metricThroughput}</dt><dd>{rate == null ? "—" : fmt(t.unitSessPerSec, { rate })}</dd></div>
          <div><dt>{t.metricElapsed}</dt><dd>{duration}</dd></div>
        </dl>
      )}
      {count > 0 && (
        <Disclosure icon={<Orbit size={16} aria-hidden />} label={`${messages.orbit} · ${fmt(messages.sourceCount, { count })}`}>
          <SourceActivity wizard={wizard} />
        </Disclosure>
      )}
      <Disclosure icon={<Terminal size={16} aria-hidden />} label={t.liveFeedTitle}>
        <ActivityLog wizard={wizard} />
      </Disclosure>
    </div>
  );
}
