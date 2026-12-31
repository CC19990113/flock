import { messages, type Locale } from "./messages";
import { progress, type Project, type ProjectTask } from "./model";

function TaskRow({ row, locale }: { row: ProjectTask; locale: Locale }) {
  const t = messages[locale];
  const { task, worktree, blocker, status } = row;
  const attention = blocker || status === "failed" || status === "needs_input" || status === "needs_review";
  return (
    <li className="space-y-1.5 py-3">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <span className="font-medium">
          <span className="mr-2 font-mono text-xs text-muted-foreground">{task.key}</span>
          {task.title || task.id}
        </span>
        <span className={attention ? "text-xs font-medium text-destructive" : "text-xs text-muted-foreground"}>
          {t.statuses[status] ?? t.unknown}
        </span>
      </div>
      <p className="text-xs text-muted-foreground">
        {task.assignee_peer || t.unknown} · {worktree?.record.path || task.workspace_path || t.noTree}
        {worktree?.exists && worktree.current_branch && <> · {worktree.current_branch}</>}
      </p>
      {task.worker_session_id && (
        <p className="text-xs text-muted-foreground">{t.worker} · <code>{task.worker_session_id}</code></p>
      )}
      {blocker && <p className="text-xs">
        {t.reasons[blocker.reason]} {blocker.keys.join(", ")}
      </p>}
      {status === "needs_input" && task.question && <p className="text-xs">{task.question}</p>}
    </li>
  );
}

export function ProjectTasks({ project, locale }: { project: Project; locale: Locale }) {
  const t = messages[locale];
  // A task may explicitly target another repository. Include its goal for context
  // without assigning the goal's other tasks or its origin session to this project.
  const groups = new Map(project.goals.map(entry => [entry.goal.id, { ...entry, tasks: [] as ProjectTask[] }]));
  for (const row of project.tasks) {
    const group = groups.get(row.goal.id) ?? { goal: row.goal, worktree: null, tasks: [] as ProjectTask[] };
    group.tasks.push(row);
    groups.set(row.goal.id, group);
  }

  return (
    <>
      <section className="space-y-2">
        <h3 className="font-semibold">{t.goals}</h3>
        {!groups.size && <p className="text-xs text-muted-foreground">{t.noGoals}</p>}
        {Array.from(groups.values(), ({ goal, worktree, tasks }) => (
          <article key={goal.id} className="rounded-xl border border-border bg-card px-4">
            <header className="flex flex-wrap items-baseline justify-between gap-2 py-3">
              <h4 className="font-medium">{goal.title || goal.id}</h4>
              <span className="text-xs text-muted-foreground">
                {worktree && <>{worktree.record.name || worktree.record.id} · </>}
                {t.statuses[goal.status] ?? t.unknown} · {tasks.length ? `${progress(tasks).done}/${tasks.length}` : t.noTasks}
              </span>
            </header>
            {tasks.length > 0 && <ul className="divide-y divide-border border-t border-border">
              {tasks.map(row => <TaskRow key={row.task.id} row={row} locale={locale} />)}
            </ul>}
          </article>
        ))}
      </section>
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
    </>
  );
}
