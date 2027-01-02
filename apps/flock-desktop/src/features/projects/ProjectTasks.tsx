import { Circle, CircleAlert, CircleCheck, CircleDot } from "lucide-react";
import { useId, type ReactNode } from "react";
import { action } from "./ProjectActions";
import { messages, type Locale } from "./messages";
import { needsAttention, progress, type Project, type ProjectTask } from "./model";

type OpenGoal = (goalId: string, taskId?: string) => void;

function TaskRow({ row, locale, onOpenGoal }: { row: ProjectTask; locale: Locale; onOpenGoal?: OpenGoal }) {
  const t = messages[locale];
  const { task, worktree, blocker, status } = row;
  const attention = needsAttention(row);
  const StatusIcon = attention ? CircleAlert : status === "done" ? CircleCheck : status === "running" ? CircleDot : Circle;
  return (
    <li className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 py-3">
      <StatusIcon size={15} aria-hidden className={attention ? "mt-0.5 text-destructive" : status === "done" || status === "running" ? "mt-0.5 text-primary" : "mt-0.5 text-muted-foreground"} />
      <div className="min-w-0 space-y-1.5">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <span className="font-medium">
            <span className="mr-2 font-mono text-xs text-muted-foreground">{task.key}</span>
            {task.title || task.id}
          </span>
          <span className="inline-flex flex-wrap items-center gap-1">
            <span className={attention ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
              {t.statuses[status] ?? t.unknown}
            </span>
            {onOpenGoal && <button type="button" className={action} onClick={() => onOpenGoal(row.goal.id, task.id)}>
              {status === "needs_input" && task.question ? t.answer : status === "needs_review" ? t.review : t.openTask}
              <span className="sr-only"> · {task.title || task.key}</span>
            </button>}
          </span>
        </div>
        <p className="text-xs text-muted-foreground">
          {task.assignee_peer || t.unknown} · {worktree?.record.path || task.workspace_path || row.goal.workspace_path || row.goal.canonical_workspace || t.noTree}
          {worktree?.exists && worktree.current_branch && <> · {worktree.current_branch}</>}
        </p>
        {task.worker_session_id && (
          <p className="text-xs text-muted-foreground">{t.worker} · <code>{task.worker_session_id}</code></p>
        )}
        {blocker && <p className="text-xs">
          {t.reasons[blocker.reason]} {blocker.keys.join(", ")}
        </p>}
        {status === "needs_input" && task.question && <p className="text-xs">{task.question}</p>}
      </div>
    </li>
  );
}

interface TaskProps {
  project: Project;
  locale: Locale;
  onOpenGoal?: OpenGoal;
  createAction?: ReactNode;
  attention: boolean;
  setAttention: (value: boolean) => void;
}

export function ProjectTasks({ project, locale, onOpenGoal, createAction, attention, setAttention }: TaskProps) {
  const t = messages[locale];
  const headingId = useId();
  const filter = attention ? "attention" : "all";
  const attentionCount = project.tasks.filter(needsAttention).length;
  // A task may explicitly target another repository. Include its goal for context
  // without assigning the goal's other tasks or its origin session to this project.
  const groups = new Map(project.goals.map(entry => [entry.goal.id, { ...entry, tasks: [] as ProjectTask[] }]));
  for (const row of project.tasks) {
    const group = groups.get(row.goal.id) ?? { goal: row.goal, worktree: null, tasks: [] as ProjectTask[] };
    group.tasks.push(row);
    groups.set(row.goal.id, group);
  }

  return (
    <section className="space-y-3" aria-labelledby={headingId}>
      <div className="flex flex-wrap items-center justify-between gap-1">
        <h3 id={headingId} className="font-semibold">{t.goals}</h3>
        {createAction}
      </div>
      {(project.tasks.length > 0 || filter !== "all") && (
        <div role="group" aria-label={t.taskFilters} className="flex flex-wrap gap-1 rounded-xl border border-border bg-secondary/40 p-1">
          {([["all", t.allTasks, project.tasks.length], ["attention", t.attentionTasks, attentionCount]] as const).map(([id, label, count]) => (
            <button key={id} type="button" aria-pressed={filter === id} onClick={() => setAttention(id === "attention")}
              className="inline-flex min-h-8 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium text-muted-foreground hover:bg-card hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring aria-pressed:bg-card aria-pressed:text-foreground aria-pressed:shadow-sm">
              {label} <span className="tabular-nums">{count}</span>
            </button>
          ))}
        </div>
      )}
      {filter === "attention" && !attentionCount && <p role="status" className="text-xs text-muted-foreground">{t.noAttentionTasks}</p>}
      {filter === "all" && !groups.size && <p className="rounded-lg border border-dashed border-border p-4 text-xs text-muted-foreground">
        {createAction ? t.startGoal : t.noGoals}
      </p>}
      {Array.from(groups.values(), ({ goal, worktree, tasks }) => {
        const visibleTasks = filter === "attention" ? tasks.filter(needsAttention) : tasks;
        if (filter === "attention" && !visibleTasks.length) return null;
        return (
          <article key={goal.id} className="rounded-xl border border-border bg-card px-4">
            <header className="flex flex-wrap items-baseline justify-between gap-2 py-3">
              <h4 className="font-medium">{goal.title || goal.id}
                {onOpenGoal && <button type="button" className={action + " ml-1"} onClick={() => onOpenGoal(goal.id)}>
                  {t.openGoal}<span className="sr-only"> · {goal.title || goal.id}</span>
                </button>}
              </h4>
              <span className="text-xs text-muted-foreground">
                {worktree && <>{worktree.record.name || worktree.record.id} · </>}
                {t.statuses[goal.status] ?? t.unknown} · {tasks.length ? `${progress(tasks).done}/${tasks.length}` : t.noTasks}
              </span>
            </header>
            {visibleTasks.length > 0 && <ul className="divide-y divide-border border-t border-border">
              {visibleTasks.map(row => <TaskRow key={row.task.id} row={row} locale={locale} onOpenGoal={onOpenGoal} />)}
            </ul>}
          </article>
        );
      })}
    </section>
  );
}

export function ReferencedPullRequests({ project, locale }: { project: Project; locale: Locale }) {
  const t = messages[locale];
  return (
    <section className="space-y-2">
      <h3 className="font-semibold">{t.pulls}</h3>
      <p className="text-xs text-muted-foreground">{project.pullRequests.length ? t.source : t.noPulls}</p>
      {project.pullRequests.map(({ url, tasks }) => (
        <article key={url} className="rounded-lg border border-border bg-card p-3 text-xs">
          <p className="select-text font-mono">{url}</p>
          <p className="mt-1 text-muted-foreground">
            {tasks.map(row => [row.goal.title || row.goal.id, row.task.key].join(" / ")).join(" · ")}
          </p>
        </article>
      ))}
    </section>
  );
}
