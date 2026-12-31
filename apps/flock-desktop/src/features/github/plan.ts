import type { CreateGoalRequest, GoalDetail } from "../../types";

export interface GitHubIssue {
  repo: string;
  number: number;
  title: string;
}

export interface IssueTarget {
  workspace: string;
  assignee: string;
  locale?: "en" | "zh-CN";
}

export function planIssue(issue: GitHubIssue, target: IssueTarget) {
  const repo = issue.repo.trim().toLowerCase();
  const key = `${repo}#${issue.number}`;
  const title = issue.title.trim();
  if (!/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\/[a-z0-9._-]+$/.test(repo)
    || /\/\.{1,2}$/.test(repo) || !Number.isSafeInteger(issue.number) || issue.number < 1
    || !title || /[\r\n]/.test(title) || !target.assignee.trim() || !target.workspace.trim()) {
    throw new RangeError("Invalid Issue target");
  }
  const [owner, name] = repo.split("/");
  const request = {
    workspace_path: target.workspace,
    title: `${key} · ${title}`,
    description: title,
    tasks: [{
      key: `gh-${owner.length}-${owner}-${name}-${issue.number}`,
      title,
      instruction: target.locale === "zh-CN"
        ? `处理 ${key} 并验证改动。`
        : `Resolve ${key} and verify the changes.`,
      assignee_peer: target.assignee,
    }],
  } satisfies CreateGoalRequest;
  return { key, repo, number: issue.number, request };
}

export type IssuePlan = ReturnType<typeof planIssue>;

/** Project the binding only. Goal events and worker output stay with the host. */
export function matchGoal(plan: IssuePlan, { goal, tasks }: GoalDetail) {
  const workspace = plan.request.workspace_path;
  if (![goal.workspace_path, goal.canonical_workspace].includes(workspace)) return;
  const matches = tasks.filter(task => task.key === plan.request.tasks[0].key);
  const task = matches[0];
  if (matches.length !== 1 || !goal.id || !task.id || task.goal_id !== goal.id
    || (task.workspace_path && ![goal.workspace_path, goal.canonical_workspace].includes(task.workspace_path))) return;
  return {
    goalId: goal.id, taskId: task.id, status: task.status, goalStatus: goal.status,
    assignee: task.assignee_peer,
    taskUpdated: task.updated_at, goalUpdated: goal.updated_at,
  };
}

export type GoalBinding = NonNullable<ReturnType<typeof matchGoal>>;
