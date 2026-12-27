import { useId } from "react";
import { Progress } from "radix-ui";
import { CircleAlert } from "lucide-react";
import { Button } from "./Controls";
import { useUiMessages } from "./messages";
import type { AsyncStateProps, CodeBlockProps, DataTableProps, ProgressBarProps } from "./index";

export function AsyncState<T>({ resource, children, empty }: AsyncStateProps<T>) {
  const { status, data, error, refreshing, retry } = resource;
  const t = useUiMessages();
  const loading = status === "loading" && data === null;
  const failed = status === "error" || (status === "ready" && data === null);

  return (
    <>
      {failed && (
        <div className="ui-load-error" role="alert">
          <CircleAlert size={16} aria-hidden="true" />
          <span>
            {error?.message || t.failed}
            {data !== null && <strong> {t.stale}</strong>}
          </span>
          <Button busy={refreshing} onClick={() => void retry()}>{t.retry}</Button>
        </div>
      )}
      {(loading || refreshing) && (
        <div className="ui-status" role="status">{loading ? t.loading : t.refreshing}</div>
      )}
      {status === "empty"
        ? <div className="ui-status" role="status">{empty ?? t.empty}</div>
        : data !== null && children(data)}
    </>
  );
}

export function ProgressBar({ value, max = 100, ...label }: ProgressBarProps) {
  const validMax = Number.isFinite(max) && max > 0;
  const amount = validMax && value !== null && Number.isFinite(value)
    ? Math.min(max, Math.max(0, value))
    : null;
  return (
    <Progress.Root {...label} className="ui-progress" value={amount} max={validMax ? max : 100}>
      <Progress.Indicator
        className="ui-progress-fill"
        style={amount === null ? undefined : { width: `${(amount / max) * 100}%` }}
      />
    </Progress.Root>
  );
}

export function DataTable<Row>({ caption, columns, rows, rowKey }: DataTableProps<Row>) {
  const id = useId();
  return (
    <div className="ui-table-scroll" tabIndex={0} role="region" aria-labelledby={id}>
      <table className="ui-table">
        <caption id={id}>{caption}</caption>
        <thead>
          <tr>{columns.map(column => <th key={column.id} scope="col">{column.header}</th>)}</tr>
        </thead>
        <tbody>
          {rows.map(row => (
            <tr key={rowKey(row)}>
              {columns.map(column => <td key={column.id}>{column.cell(row)}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function CodeBlock({ code, language }: CodeBlockProps) {
  const t = useUiMessages();
  return (
    <pre className="ui-code" tabIndex={0} role="region" aria-label={language || t.code}>
      <code data-language={language}>{code}</code>
    </pre>
  );
}
