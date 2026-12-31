import { useSyncExternalStore } from "react";
import { CircleDot, GitBranch, GitPullRequest, ListTodo } from "lucide-react";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { messages } from "./messages";
import { MAX_REPAIRS, type GitHubWorkflow } from "./workflow";

export interface GitHubPanelProps {
  workflow: GitHubWorkflow;
  locale: keyof typeof messages;
}

export function GitHubPanel({ workflow, locale }: GitHubPanelProps) {
  const t = messages[locale];
  const state = useSyncExternalStore(
    workflow.subscribe, workflow.getSnapshot, workflow.getSnapshot,
  );
  const { plan, ref, binding, pending, published, ci, attempts, handedOff } = state;
  const failure = ci?.status === "failed" ? ci.failure : undefined;
  const action = workflow.action;
  const access = action && workflow.availability(action.id);
  const task = plan.request.tasks[0];
  const notice = pending ? t.busy
    : state.problem ? t.verify
    : handedOff ? t.handedOff
    : access ? t[access]
    : binding && binding.goalStatus !== "active" && binding.goalStatus !== "completed"
      ? t.goalStatus[binding.goalStatus]
    : ci?.status === "running" ? t.checking
    : published ? t.linked : t.waiting;

  return (
    <section aria-label={t.region} aria-busy={!!pending}
      className="min-w-0 overflow-hidden rounded-xl border border-border bg-card text-card-foreground shadow-xs">
      <header className="space-y-2 p-4">
        <div className="flex flex-wrap items-center gap-2 text-xs font-medium text-muted-foreground">
          <CircleDot aria-hidden className="size-4 text-primary" />
          <span className="min-w-0 flex-1 break-all font-mono">{plan.key}</span>
          {ref.pr && <Badge variant="secondary"><GitPullRequest aria-hidden />PR #{ref.pr}</Badge>}
        </div>
        <h3 className="text-sm leading-snug font-semibold [overflow-wrap:anywhere]">{task.title}</h3>
      </header>
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] items-baseline gap-x-4 gap-y-3 px-4 pb-4 text-xs">
        <dt className="flex items-center gap-1.5 text-muted-foreground">
          <ListTodo aria-hidden className="size-3.5" />{t.task}
        </dt>
        <dd className="flex flex-wrap items-center gap-2 break-all">
          {binding && <code>{binding.goalId} / {binding.taskId}</code>}
          <span>{binding?.assignee ?? task.assignee_peer}</span>
          <Badge variant="outline">{binding ? t.status[binding.status] : t.draft}</Badge>
        </dd>
        <dt className="flex items-center gap-1.5 text-muted-foreground">
          <GitBranch aria-hidden className="size-3.5" />{t.branch}
        </dt>
        <dd className="break-all font-mono">{ref.branch} <span className="text-muted-foreground">· {ref.head}</span></dd>
      </dl>
      {ci && (
        <div className="space-y-2 border-t border-border px-4 py-3 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-medium">CI #{ci.run}</span>
            <Badge variant={failure ? "destructive" : ci.status === "passed" ? "success" : "secondary"}>
              {t.ci[ci.status]}
            </Badge>
            <span className="ml-auto text-muted-foreground tabular-nums">{t.repairs} {attempts}/{MAX_REPAIRS}</span>
          </div>
          {failure && (
            <div className="space-y-1 rounded-md bg-destructive/5 p-3 [overflow-wrap:anywhere]">
              <p className="font-medium">{failure.check} › {failure.step}</p>
              <p>{failure.summary}</p>
              {failure.file && (
                <code className="block text-muted-foreground">
                  {failure.file}{failure.line && `:${failure.line}`}
                </code>
              )}
              {action?.kind === "todo" && (
                <p className="pt-1 font-medium text-destructive dark:text-red-300">{t[action.reason]}</p>
              )}
            </div>
          )}
        </div>
      )}
      <footer className="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-muted/30 px-4 py-3">
        <span role="status" className="text-xs text-muted-foreground">{notice}</span>
        {action && (
          <Button size="sm" disabled={access !== "ready"} onClick={() => void workflow.run(action.id)}>
            {t.actions[action.kind]}
          </Button>
        )}
      </footer>
    </section>
  );
}
