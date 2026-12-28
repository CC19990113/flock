import { CheckCircle2, TriangleAlert } from "lucide-react";
import { formatCounts } from "../../../../formatCounts";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { SessionGraphProgressPayload } from "../../../../types";
import { validIndexReport } from "../model";
import { metric, syncMetrics } from "./metrics";
import { syncMessages } from "./messages";
import styles from "./sync.module.css";

export function syncFailures(report: SessionGraphProgressPayload["report"]) {
  return Array.isArray(report?.failed) ? report.failed.filter(item =>
    typeof item?.path === "string" && typeof item.reason === "string") : [];
}

export function IndexFailures({ failures }: { failures: ReturnType<typeof syncFailures> }) {
  const { resolvedLocale } = usePreferences();
  if (!failures.length) return null;
  return (
    <details className={styles.warning} style={{ overflowWrap: "anywhere" }}>
      <summary>{formatCounts(syncMessages[resolvedLocale].incomplete, { count: failures.length })}</summary>
      <ul>
        {failures.map((item, i) => <li key={i}>{item.path} · {item.reason}</li>)}
      </ul>
    </details>
  );
}

export function SyncReport({ progress, classic = false }: {
  progress: SessionGraphProgressPayload;
  classic?: boolean;
}) {
  const { t, resolvedLocale } = usePreferences();
  const messages = syncMessages[resolvedLocale];
  const { report } = progress;
  const failures = syncFailures(report);
  if (progress.phase !== "done" || progress.error || !validIndexReport(report)) {
    return <>
      {report && !validIndexReport(report) && <div role="alert">{messages.invalidReport}</div>}
      <IndexFailures key={progress.run_id} failures={failures} />
    </>;
  }
  const partial = failures.length > 0;
  const Icon = partial ? TriangleAlert : CheckCircle2;
  const color = partial ? "var(--amber)" : "var(--green)";
  const { duration, processed, entries } = syncMetrics(progress);
  return (
    <>
      <div className={classic ? "sg-zero-bar" : undefined} style={{ borderColor: color }}>
        {classic && <Icon size={15} aria-hidden style={{ color, flexShrink: 0 }} />}
        <div>
          {formatCounts(partial ? messages.totals : t.wizard.doneSummary, {
            sessions: metric(report?.sessions) ?? processed,
            entries: metric(report?.entries) ?? entries ?? "—",
            workspaces: metric(report?.workspaces) ?? "—",
            elapsed: duration,
          })}
          {report && (
            <div>{fmt(messages.changes, {
              added: metric(report.added) ?? "—", updated: metric(report.updated) ?? "—",
              removed: metric(report.removed) ?? "—", skipped: metric(report.skipped) ?? "—",
            })}</div>
          )}
        </div>
      </div>
      <IndexFailures key={progress.run_id} failures={failures} />
    </>
  );
}
