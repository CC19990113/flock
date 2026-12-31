import type { CreateGoalRequest, GoalTaskInput } from "../../types";

export const roles = ["development", "testing", "review"] as const;
export type Role = (typeof roles)[number];

export interface WorkflowStep {
  key: string;
  title: string;
  role: Role;
  blocked_by: string[];
  acceptance: string;
}

export interface WorkflowTemplate {
  name: string;
  acceptance: string;
  steps: WorkflowStep[];
}

export type Overrides = Partial<Record<Role, Pick<GoalTaskInput, "assignee_peer" | "model">>>;

export function roleNames(zh: boolean) {
  return zh
    ? { development: "开发", testing: "测试", review: "审核" }
    : { development: "Development", testing: "Testing", review: "Review" };
}

export function starterWorkflow(zh: boolean): WorkflowTemplate {
  return {
    name: zh ? "开发、测试与审核" : "Develop, test and review",
    acceptance: zh ? "测试通过，审核意见均已处理" : "Tests pass and review feedback is resolved",
    steps: [
      {
        key: "T1", role: "development", blocked_by: [],
        title: zh ? "实现需求" : "Implement the change",
        acceptance: zh ? "实现满足目标要求" : "The change meets the objective",
      },
      {
        key: "T2", role: "testing", blocked_by: ["T1"],
        title: zh ? "验证实现" : "Test the change",
        acceptance: zh ? "记录测试范围与结果" : "Test coverage and results are documented",
      },
      {
        key: "T3", role: "review", blocked_by: ["T2"],
        title: zh ? "审核变更" : "Review the change",
        acceptance: zh ? "确认没有阻塞问题" : "No blocking issues remain",
      },
    ],
  };
}

export type WorkflowIssue =
  | "unreadable" | "invalidTemplate" | "privateText" | "duplicateName" | "changed"
  | "invalidKey" | "duplicateKey" | "duplicateDependency" | "unknownDependency" | "cycle";

export class WorkflowError extends Error {
  readonly issue: WorkflowIssue;

  constructor(issue: WorkflowIssue) {
    super(issue);
    this.issue = issue;
  }
}

export function assertDependencies(tasks: Pick<GoalTaskInput, "key" | "blocked_by">[]) {
  const remaining = new Map<string, number>();
  const followers = new Map<string, string[]>();
  for (const task of tasks) {
    const key = task.key.trim();
    if (!key || /[,\r\n]/.test(key)) throw new WorkflowError("invalidKey");
    if (remaining.has(key)) throw new WorkflowError("duplicateKey");
    remaining.set(key, task.blocked_by?.length ?? 0);
    followers.set(key, []);
  }
  for (const task of tasks) {
    const seen = new Set<string>();
    for (const value of task.blocked_by ?? []) {
      const dependency = value.trim();
      const next = followers.get(dependency);
      if (!next) throw new WorkflowError("unknownDependency");
      if (seen.has(dependency)) throw new WorkflowError("duplicateDependency");
      seen.add(dependency);
      next.push(task.key.trim());
    }
  }
  const ready = [...remaining.keys()].filter(key => !remaining.get(key));
  while (ready.length) {
    const key = ready.pop()!;
    remaining.delete(key);
    for (const next of followers.get(key)!) {
      const count = remaining.get(next)! - 1;
      remaining.set(next, count);
      if (!count) ready.push(next);
    }
  }
  if (remaining.size) throw new WorkflowError("cycle");
}

// The Goal API carries role and step criteria in the editable instruction.
export function instantiateWorkflow(
  template: WorkflowTemplate,
  overrides: Overrides,
  zh: boolean,
): Pick<CreateGoalRequest, "acceptance" | "tasks"> {
  assertDependencies(template.steps);
  const names = roleNames(zh);
  return {
    acceptance: template.acceptance,
    tasks: template.steps.map(({ key, title, role, blocked_by, acceptance }) => ({
      key: key.trim(),
      title,
      blocked_by: blocked_by.map(value => value.trim()),
      assignee_peer: overrides[role]?.assignee_peer.trim() ?? "",
      model: overrides[role]?.model?.trim() || undefined,
      instruction: [
        (zh ? "角色" : "Role") + " · " + names[role],
        title,
        (zh ? "验收条件" : "Acceptance") + " · " + acceptance,
      ].join("\n"),
    })),
  };
}
