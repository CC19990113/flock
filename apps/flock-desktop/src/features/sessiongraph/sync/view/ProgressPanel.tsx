import { CheckCircle2, ChevronDown, CircleAlert, Orbit, Terminal } from "lucide-react";
import type { ReactNode } from "react";
import { SessionGraphRingParticles } from "../../../../components/SessionGraphRingParticles";
import { Badge, Button, Collapsible, ProgressBar } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { SessionGraphSourceProgress } from "../../../../types";
import type { SyncProgress } from "../model";
import { useFeed } from "./useFeed";
import { useOrbitVisibility, type Wizard } from "./useSyncWizard";
import styles from "./sync.module.css";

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

function OrbitGraphic({ sources, status }: {
  sources: SessionGraphSourceProgress[];
  status: SyncProgress;
}) {
  const { ref, moving } = useOrbitVisibility(status.animate);
  const pct = status.value;
  return (
    <div className={styles.orbit} ref={ref} aria-hidden="true" data-sync-orbit={moving ? "live" : "static"}>
      <svg viewBox="0 0 520 240" focusable="false">
        <ellipse cx="260" cy="124" rx="188" ry="96" fill="none" stroke="var(--border-control)" strokeDasharray="2 6" />
        {sources.map((source, index) => {
          const a = 2 * Math.PI * index / sources.length - Math.PI / 2;
          const x = 260 + 188 * Math.cos(a);
          const y = 124 + 96 * Math.sin(a);
          const active = source.status === "parsing" || source.status === "scanning";
          const done = source.status === "done" || status.phase === "done";
          const path = `M${x},${y} Q260,${y} 260,124`;
          return (
            <g key={source.source} fill={done ? "var(--status-success-fg)" : "var(--accent)"}>
              <path d={path} fill="none" stroke="var(--border-control)" strokeDasharray={active ? undefined : "3 5"} />
              {moving && active && !done && (
                <circle r="3"><animateMotion dur="1.8s" repeatCount="indefinite" path={path} /></circle>
              )}
              <circle cx={x} cy={y} r="13" fill="var(--bg-surface)" stroke="currentColor" />
              <text x={x} y={y + 4} textAnchor="middle" fontSize="12">{index + 1}</text>
            </g>
          );
        })}
        <g transform="translate(260 124)">
          <circle r="40" fill="var(--bg-surface)" stroke="var(--border-strong)" strokeWidth="5" />
          {pct !== null && (
            <circle r="40" fill="none" stroke="var(--accent)" strokeWidth="5" pathLength="100"
              strokeDasharray={`${pct} 100`} transform="rotate(-90)" />
          )}
          <text textAnchor="middle" y="6" fontSize="18" fontWeight="650" fill="currentColor">
            {pct === null ? "—" : `${pct}%`}
          </text>
        </g>
      </svg>
      <SessionGraphRingParticles className={styles.canvas} pct={pct ?? 0}
        active={moving} isDone={status.phase === "done"} isError={status.phase === "error"} />
    </div>
  );
}

function SourceActivity({ wizard }: ProgressProps) {
  const { t: { wizard: t } } = usePreferences();
  const { progress, status, messages } = wizard;
  const sources = progress?.per_source ?? [];
  return (
    <div className={styles.details}>
      <OrbitGraphic sources={sources} status={status} />
      <ol className={styles.legend}>
        {sources.map(source => {
          const done = source.status === "done" || status.phase === "done";
          const value = done ? 100 : source.discovered > 0
            ? (source.processed / source.discovered) * 100 : null;
          const label = done ? t.sourceStatus.done : t.sourceStatus[source.status] ?? source.status;
          return (
            <li key={source.source}>
              <div className={styles.row}>
                <strong>{source.source}</strong>
                <Badge tone={done ? "success" : "neutral"}>{label}</Badge>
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
  const failed = !running && !done;
  const phaseName = phase ? t.phaseLabels[phase] ?? phase : messages.waiting;
  const report = progress?.report;
  const elapsed = report?.elapsedMs ?? progress?.elapsed_ms;
  const duration = elapsed == null ? "—" : `${(elapsed / 1000).toFixed(1)}s`;
  const throughput = progress && elapsed && elapsed > 200
    ? fmt(t.unitSessPerSec, { rate: (progress.processed_sessions * 1000 / elapsed).toFixed(1) })
    : "—";
  const detail = [progress?.current_source, progress?.current_workspace].filter(Boolean).join(" · ");
  const count = progress?.per_source?.length ?? 0;

  return (
    <div className={styles.stack} data-animate={animate} data-sync-phase={phase ?? "waiting"}>
      <div className={styles.row}>
        <div className={styles.phase} role="status">
          {failed ? <CircleAlert size={18} aria-hidden /> : done ? <CheckCircle2 size={18} aria-hidden /> : null}
          {done ? t.doneTitle : failed ? messages.failed : fmt(t.syncingSubtitle, { phase: phaseName })}
        </div>
        {value !== null && <strong className={styles.percent}>{value}%</strong>}
      </div>
      {failed ? (
        <div role="alert" className={styles.error}>
          {status.error || (phase === "error" ? t.phaseLabels.error : messages.stopped)}
        </div>
      ) : <ProgressBar aria-label={t.syncingTitle} value={value} />}
      {detail && <span className={styles.path}>{detail}</span>}
      {done && report && (
        <div>{fmt(t.doneSummary, {
          sessions: report.sessions, entries: report.entries, workspaces: report.workspaces, elapsed: duration,
        })}</div>
      )}
      {done && !!report?.failed?.length && (
        <details className={styles.warning}>
          <summary>{fmt(messages.incomplete, { count: report.failed.length })}</summary>
          {report.failed.map(({ path, reason }, i) => <div key={i}>{path} · {reason}</div>)}
        </details>
      )}
      {progress && (
        <dl className={styles.metrics}>
          <div><dt>{t.metricProcessed}</dt><dd>{progress.processed_sessions ?? "—"} / {progress.total_sessions || "—"}</dd></div>
          <div><dt>{t.metricEntries}</dt><dd>{progress.entries_indexed?.toLocaleString(resolvedLocale) ?? "—"}</dd></div>
          <div><dt>{t.metricThroughput}</dt><dd>{throughput}</dd></div>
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
