import { useId, useMemo, useState } from "react";
import { BarChart3 } from "lucide-react";
import { usageMessages } from "./messages";
import { adaptUsage, summarizeUsage, type UsageData, type UsageDimension, type UsageQuery, type UsageRow } from "./usage";

type Totals = ReturnType<typeof summarizeUsage>["total"];
type Labels = ReturnType<typeof usageMessages>;

function amount(currency: string, micros: bigint) {
  const digits = String(micros).padStart(7, "0");
  const fraction = digits.slice(-6).replace(/0+$/, "").padEnd(2, "0");
  return currency + " " + digits.slice(0, -6) + "." + fraction;
}

function Costs({ total, t }: { total: Totals; t: Labels }) {
  if (!total.costs.length) return <span className="text-muted-foreground">{t.noCost}</span>;
  return (
    <div className="space-y-1">
      {total.costs.map(cost => (
        <div key={cost.currency} className="flex flex-wrap gap-x-4">
          {(["measured", "estimated"] as const).map(kind => cost[kind] !== null && (
            <span key={kind} className="whitespace-nowrap">
              <span className="text-xs text-muted-foreground">
                {kind === "measured" ? t.reported : t.estimated}
              </span>{" "}
              {amount(cost.currency, cost[kind])}
            </span>
          ))}
        </div>
      ))}
      {total.unpriced > 0 && <p className="text-xs text-muted-foreground">{t.unpriced} · {total.unpriced}</p>}
    </div>
  );
}

const dimensions = ["project", "model", "agent", "day"] as const;
const fieldClass = "h-8 w-full min-w-0 rounded-md border border-input bg-card px-2 text-xs text-foreground " +
  "shadow-[var(--field-shadow)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";

function Outcomes({ total, t }: { total: Totals; t: Labels }) {
  if (!total.tasks.length && !total.pullRequests.length) {
    return <span className="text-muted-foreground">{t.noLinks}</span>;
  }
  return (
    <details>
      <summary className="cursor-pointer rounded-sm font-medium focus-visible:outline-ring">
        {[
          total.tasks.length ? t.tasks + " · " + total.tasks.length : null,
          total.pullRequests.length ? t.prs + " · " + total.pullRequests.length : null,
        ].filter(Boolean).join(" / ")}
      </summary>
      <ul className="mt-1.5 space-y-1 break-words text-muted-foreground">
        {total.tasks.map(task => (
          <li key={JSON.stringify([task.goalId, task.id])}><bdi>{task.goalId} / {task.key}</bdi></li>
        ))}
        {total.pullRequests.map(pr => (
          <li key={JSON.stringify([pr.repo_root, pr.number])}><bdi>{pr.repo_root} #{pr.number}</bdi></li>
        ))}
      </ul>
    </details>
  );
}

function Breakdown({ total, t, counts }: { total: Totals; t: Labels; counts: Intl.NumberFormat }) {
  return (
    <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs font-normal text-muted-foreground">
      {(["measured", "estimated", "mixed"] as const).map(kind => total[kind] > 0 && (
        <span key={kind}>{t[kind]} {counts.format(total[kind])}</span>
      ))}
      {total.unknown > 0 && <span>{t.missing} · {counts.format(total.unknown)}</span>}
    </div>
  );
}

type Filters = Omit<UsageQuery, "groupBy" | "day">;

function FilterSelect({ id, field, value, rows, t, onChange }: {
  id: string;
  field: "agent" | "model" | "project";
  value?: string | null;
  rows: readonly UsageRow[];
  t: Labels;
  onChange: (value: string | null | undefined) => void;
}) {
  const options = useMemo(() => {
    const keys = new Set(rows.map(row => row[field]));
    if (value !== undefined) keys.add(value);
    return [...keys].sort(compareKeys);
  }, [rows, field, value]);
  const encode = (key?: string | null) => key === undefined ? "" : JSON.stringify(key);
  return (
    <div className="min-w-0 space-y-1">
      <label htmlFor={id} className="text-xs text-muted-foreground">{t[field]}</label>
      <select id={id} className={fieldClass} value={encode(value)}
        onChange={event => onChange(options.find(key => encode(key) === event.currentTarget.value))}>
        <option value="">{t.all}</option>
        {options.map(key => <option key={encode(key)} value={encode(key)}>{key ?? t.unknown}</option>)}
      </select>
    </div>
  );
}

function compareKeys(a: string | null, b: string | null) {
  return a === b ? 0 : a === null ? 1 : b === null ? -1 : a.localeCompare(b);
}

export interface UsageViewProps {
  data: UsageData;
  locale?: string;
  /** Restrict the entire panel, including filter choices, to one exact repo_root. */
  repoRoot?: string;
}

export function UsageView(props: UsageViewProps) {
  return <UsagePanel key={JSON.stringify(props.repoRoot ?? null)} {...props} />;
}

function UsagePanel({ data, locale = "en", repoRoot }: UsageViewProps) {
  const id = useId();
  const t = usageMessages(locale);
  const rows = useMemo(() => adaptUsage(data).filter(row =>
    repoRoot === undefined || row.project === repoRoot), [data, repoRoot]);
  const [groupBy, setGroupBy] = useState<UsageDimension>(repoRoot === undefined ? "project" : "agent");
  const [filters, setFilters] = useState<Filters>({});
  const { total, groups, invalidRange } = summarizeUsage(rows, { ...filters, groupBy });
  groups.sort((a, b) => compareKeys(a.key, b.key));
  const counts = new Intl.NumberFormat(locale.startsWith("zh") ? "zh-CN" : "en");

  return (
    <section aria-labelledby={id} className="min-w-0 space-y-4 text-sm text-foreground">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h2 id={id} className="flex items-center gap-2 font-semibold">
          <BarChart3 aria-hidden="true" className="size-4 text-primary" />
          {t.title}
        </h2>
        <div className="flex items-center gap-2 text-xs">
          <label className="whitespace-nowrap text-muted-foreground" htmlFor={id + "-by"}>{t.group}</label>
          <select id={id + "-by"} className={fieldClass} value={groupBy}
            onChange={event => setGroupBy(event.currentTarget.value as UsageDimension)}>
            {dimensions.map(key => <option key={key} value={key}>{t[key]}</option>)}
          </select>
        </div>
      </header>
      <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,9rem),1fr))] items-end gap-2">
        {(["project", "model", "agent"] as const).map(field =>
          field === "project" && repoRoot !== undefined ? null : (
            <FilterSelect key={field} field={field} id={id + "-" + field} rows={rows}
              t={t} value={filters[field]} onChange={value => setFilters({ ...filters, [field]: value })} />
          ))}
        {(["from", "to"] as const).map(field => (
          <div key={field} className="min-w-0 space-y-1">
            <label htmlFor={id + "-" + field} className="text-xs text-muted-foreground">{t[field]}</label>
            <input type="date" id={id + "-" + field} className={fieldClass}
              aria-invalid={invalidRange} aria-describedby={invalidRange ? id + "-error" : undefined}
              value={filters[field] ?? ""}
              onChange={event => setFilters({ ...filters, [field]: event.currentTarget.value })} />
          </div>
        ))}
        <button type="button" onClick={() => setFilters({})}
          className="h-8 rounded-md px-2 text-xs font-medium hover:bg-accent focus-visible:outline-ring">
          {t.reset}
        </button>
      </div>
      {!invalidRange && (filters.from || filters.to) && rows.some(row => row.day === null) && (
        <p className="text-xs text-muted-foreground">{t.excluded}</p>
      )}
      {invalidRange ? (
        <p role="alert" id={id + "-error"} className="text-xs text-destructive">{t.invalid}</p>
      ) : !groups.length ? (
        <p role="status" className="rounded-xl border border-dashed border-border p-6 text-center text-muted-foreground">
          {rows.length ? t.noMatch : t.empty}
        </p>
      ) : (
        <UsageResults total={total} groups={groups} groupBy={groupBy} t={t} counts={counts} />
      )}
    </section>
  );
}

function UsageResults({ total, groups, groupBy, t, counts }: {
  total: Totals;
  groups: ReturnType<typeof summarizeUsage>["groups"];
  groupBy: UsageDimension;
  t: Labels;
  counts: Intl.NumberFormat;
}) {
  return (
    <>
      <dl className="grid gap-px overflow-hidden rounded-xl border border-border bg-border tabular-nums sm:grid-cols-2">
        <div className="space-y-1.5 bg-card p-4">
          <dt className="text-xs text-muted-foreground">{t.tokens}</dt>
          <dd aria-live="polite" aria-atomic="true" className="text-2xl font-semibold tracking-tight">
            {total.tokens === null ? "—" : counts.format(total.tokens)}
          </dd>
          <dd><Breakdown total={total} t={t} counts={counts} /></dd>
        </div>
        <div className="space-y-1.5 bg-card p-4">
          <dt className="text-xs text-muted-foreground">{t.cost}</dt>
          <dd className="font-medium"><Costs total={total} t={t} /></dd>
        </div>
      </dl>
      {total.fromSummary && (
        <p className="text-xs text-muted-foreground">
          {t.summary} {total.mixed > 0 && t.mixedHint}
        </p>
      )}
      {groupBy !== "model" && total.requestedModel > 0 && (
        <p className="text-xs text-muted-foreground">{t.requested} · {total.requestedModel}</p>
      )}
      <div className="overflow-x-auto rounded-xl border border-border focus-visible:outline-ring"
        tabIndex={0} role="region" aria-label={t[groupBy]}>
        <table className="w-full min-w-[40rem] text-left text-xs tabular-nums">
          <caption className="sr-only">{t.title} · {t[groupBy]}</caption>
          <thead className="bg-muted/60 text-muted-foreground">
            <tr>
              {[t[groupBy], t.tokens, t.cost, t.outcomes].map(label => (
                <th key={label} scope="col" className="px-4 py-2 font-medium">{label}</th>
              ))}
            </tr>
          </thead>
          <tbody className="divide-y divide-border">
            {groups.map(group => (
              <tr key={JSON.stringify(group.key)} className="align-top hover:bg-muted/30">
                <th scope="row" className="max-w-56 break-words px-4 py-3 font-medium">
                  <bdi>{group.key ?? t.unknown}</bdi>
                  {groupBy === "model" && group.requestedModel > 0 && (
                    <span className="mt-1 block font-normal text-muted-foreground">
                      {t.requested} · {group.requestedModel}
                    </span>
                  )}
                </th>
                <td className="min-w-36 space-y-1.5 px-4 py-3">
                  <div className="flex items-center gap-3 font-semibold">
                    {group.tokens === null ? "—" : counts.format(group.tokens)}
                    {group.tokens !== null && total.tokens !== null && (
                      <div aria-hidden="true" className="h-1 w-16 overflow-hidden rounded-full bg-muted">
                        <div className="h-full rounded-full bg-primary"
                          style={{ width: (100 * group.tokens / total.tokens) + "%" }} />
                      </div>
                    )}
                  </div>
                  <Breakdown total={group} t={t} counts={counts} />
                </td>
                <td className="px-4 py-3"><Costs total={group} t={t} /></td>
                <td className="max-w-56 px-4 py-3"><Outcomes total={group} t={t} /></td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {(total.tasks.length > 0 || total.pullRequests.length > 0) && (
        <div className="flex flex-wrap gap-2 text-xs">
          <span className="text-muted-foreground">{t.unique}</span>
          <Outcomes total={total} t={t} />
        </div>
      )}
    </>
  );
}
