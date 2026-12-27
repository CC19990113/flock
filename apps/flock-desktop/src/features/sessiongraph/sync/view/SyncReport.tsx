import { CheckCircle2, TriangleAlert } from "lucide-react";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { SessionGraphProgressPayload } from "../../../../types";
import { syncMessages } from "./messages";
import styles from "./sync.module.css";

export function syncFailures(report: SessionGraphProgressPayload["report"]) {
  return Array.isArray(report?.failed) ? report.failed : [];
}

export function SyncReport({ progress, classic = false }: {
  progress: SessionGraphProgressPayload;
  classic?: boolean;
}) {
  const { t, resolvedLocale } = usePreferences();
  const messages = syncMessages[resolvedLocale];
  const { report } = progress;
  const failures = syncFailures(report);
  const partial = failures.length > 0;
  const Icon = partial ? TriangleAlert : CheckCircle2;
  const color = partial ? "var(--amber)" : "var(--green)";
  const elapsed = report?.elapsedMs ?? progress.elapsed_ms;
  return (
    <>
      <div className={classic ? "sg-zero-bar" : undefined} style={{ borderColor: color }}>
        {classic && <Icon size={15} aria-hidden style={{ color, flexShrink: 0 }} />}
        <div>
          {fmt(partial ? messages.totals : t.wizard.doneSummary, {
            sessions: report?.sessions ?? progress.processed_sessions ?? "—",
            entries: report?.entries ?? progress.entries_indexed ?? "—",
            workspaces: report?.workspaces ?? "—",
            elapsed: elapsed == null ? "—" : (elapsed / 1000).toFixed(1) + "s",
          })}
          {report && (
            <div>{fmt(messages.changes, {
              added: report.added ?? "—", updated: report.updated ?? "—",
              removed: report.removed ?? "—", skipped: report.skipped ?? "—",
            })}</div>
          )}
        </div>
      </div>
      {partial && (
        <details key={progress.run_id} className={styles.warning} style={{ overflowWrap: "anywhere" }}>
          <summary>{fmt(messages.incomplete, { count: failures.length })}</summary>
          <ul>
            {failures.map((item, i) => <li key={i}>{item?.path ?? "—"} · {item?.reason ?? "—"}</li>)}
          </ul>
        </details>
      )}
    </>
  );
}
