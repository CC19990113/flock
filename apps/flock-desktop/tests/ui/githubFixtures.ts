import type { GoalDetail } from "../../src/types";
import { planIssue } from "../../src/features/github/plan";
import type { CiEvent } from "../../src/features/github/ci";

export const issue = { repo: "North/Maps", number: 17, title: "Keep the route visible" };
export const target = { workspace: "/project", assignee: "worker" };

export const plan = planIssue(issue, target);
export function detail(): GoalDetail {
  return {
    goal: {
      id: "route", title: plan.request.title, description: "", workspace_path: target.workspace,
      canonical_workspace: target.workspace, origin_peer: "planner", room_id: "map", status: "active",
      callback_mode: "notify", lease_timeout_secs: 60, created_at: 1, updated_at: 2,
    },
    tasks: [{
      ...plan.request.tasks[0], id: "fix", goal_id: "route", status: "done", blocked_by: [],
      attempt: 1, retry_count: 0, created_at: 1, updated_at: 2,
    }],
    recent_events: [],
  };
}

export const ref = { branch: "fix/route", head: "revision-1" };
export const input = { issue, target, ref };

export const linked = { ...input, ref: { ...ref, pr: 35 }, goal: detail() };
export const failure = { check: "Desktop", step: "Unit tests", file: "src/map.ts", line: 42, summary: "Route missing" };
export function failed(run: number, head = ref.head): CiEvent {
  return {
    ...linked.ref, head, repo: issue.repo, run, eventId: `failed-${run}`,
    status: "failed", failure: { ...failure },
  };
}
