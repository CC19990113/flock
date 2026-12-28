import { type RefObject } from "react";
import { Badge, Button, DataTable, Dialog } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import type { DoctorState } from "./doctor";
import { harnessMessages } from "./messages";

interface Props {
  state: DoctorState;
  retry: () => void;
  close: () => void;
  returnFocusRef?: RefObject<HTMLButtonElement | null>;
}

export function DoctorReport({ state, retry, close, returnFocusRef }: Props) {
  const { t: { harnesses: labels }, resolvedLocale } = usePreferences();
  const m = harnessMessages[resolvedLocale];
  const { checking, report, stale, error } = state;
  const footer = <>
    <Button busy={checking} onClick={retry}>{m.retry}</Button>
    <Button onClick={close}>{labels.close}</Button>
  </>;
  const body = <>
    {checking && <div role="status">{m.checking}</div>}
    {error && <div role="alert">{error}</div>}
    {stale && report && <div role="status"><Badge tone="warning">{m.stale}</Badge></div>}
    {report && (report.rows.length === 0 ? <div role="status">{m.noChecks}</div> : <>
      <div role="status">
        {!stale && !report.failed && !report.unknown && <Badge tone="success">{labels.pass}</Badge>}{" "}
        {fmt(m.summary, { total: report.rows.length, failed: report.failed, unknown: report.unknown })}
      </div>
      <DataTable
        caption={labels.doctorReportTitle}
        columns={[
          { id: "status", header: labels.colStatus, cell: row =>
            <Badge tone={row.status === "fail" ? "danger" : row.status === "unknown" ? "warning" : "success"}>
              {row.status === "fail" ? labels.fail : row.status === "unknown" ? m.unknown : labels.pass}
            </Badge> },
          { id: "check", header: labels.colCheck, cell: row => row.name },
          { id: "target", header: labels.colTarget, cell: row => row.target ?? "—" },
          { id: "details", header: labels.colDetails, cell: row => row.message },
        ]}
        rows={report.rows}
        rowKey={row => row.index}
      />
    </>)}
  </>;

  return returnFocusRef ? (
    <Dialog open title={labels.doctorReportTitle} returnFocusRef={returnFocusRef}
      onOpenChange={open => { if (!open) close(); }} footer={footer}>
      {body}
    </Dialog>
  ) : (
    <section className="card" aria-label={labels.doctorReportTitle}>
      <strong>{labels.doctorReportTitle}</strong>
      {body}
      <div className="harness-toolbar-actions">{footer}</div>
    </section>
  );
}
