import type { InboxSources } from "../../src/features/inbox/model";
import type { GoalDetail, GoalTask, RoomApproval } from "../../src/types";

export const empty: InboxSources = { approvals: [], approvalAlerts: [], goals: [], deliveries: [], sessions: [] };
export const approval: RoomApproval = {
  id: "request", room_id: "room", peer_id: "peer", session_id: "session",
  source: "mcp", kind: "command", title: "Run checks", detail: "Review the checks",
  status: "pending", created_at: 10,
};

export function task(status: GoalTask["status"], id: string = status): GoalTask {
  return {
    id, goal_id: "goal", key: id, title: "Review " + id, instruction: "", assignee_peer: "peer",
    blocked_by: [], status, attempt: 1, retry_count: 0, created_at: 10, updated_at: 20,
    question: status === "needs_input" ? "What should change?" : undefined,
  };
}

export function goal(tasks: GoalTask[] = [], status: GoalDetail["goal"]["status"] = "needs_attention"): GoalDetail {
  return {
    goal: {
      id: "goal", title: "Project", description: "Plan", workspace_path: "", canonical_workspace: "",
      origin_peer: "peer", room_id: "room", status, callback_mode: "notify", lease_timeout_secs: 30,
      created_at: 10, updated_at: 20,
    },
    tasks, recent_events: [],
  };
}
