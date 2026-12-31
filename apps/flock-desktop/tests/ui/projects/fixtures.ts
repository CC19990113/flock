import type { GoalDetail, GoalTask, Room, SessionRef, WorktreeStatusView } from "../../../src/types";

export function tree(id: string, repo_root = "/code/site"): WorktreeStatusView {
  return {
    record: {
      id, repo_root, path: "/trees/" + id, branch: "feature/" + id, name: id,
      base_ref: "main", cow_backend: "fallback_copy", sparse_paths: [], artifacts: [],
      created_at: 1, last_used_at: 1,
    },
    exists: true, dirty: false, is_merged: false, current_branch: id,
    disk: { logical_bytes: 0, physical_bytes: 0, estimated_saved_bytes: 0 },
  };
}


export function room(id: string, extra: Partial<Room> = {}): Room {
  return { id, title: id, created_at: 1, updated_at: 1, ...extra };
}

export function task(key: string, extra: Partial<GoalTask> = {}): GoalTask {
  return {
    id: "task-" + key, key, goal_id: "g", title: key, status: "pending", blocked_by: [],
    instruction: "", assignee_peer: "dev", attempt: 1, retry_count: 0, created_at: 1, updated_at: 1,
    ...extra,
  };
}

export function goal(tasks: GoalTask[] = []): GoalDetail {
  return {
    goal: {
      id: "g", title: "Release", description: "", workspace_path: "", canonical_workspace: "",
      origin_peer: "lead", room_id: "planning", status: "active", callback_mode: "notify",
      lease_timeout_secs: 60, created_at: 1, updated_at: 1,
    },
    tasks, recent_events: [],
  };
}

export function session(peer_id: string, session_id: string, extra: Partial<SessionRef> = {}): SessionRef {
  return { peer_id, session_id, run_state: "idle", updated_at: 1, ...extra };
}
