import type { PeerStatusSummary, GoalDetail, GoalStatus, GoalTaskStatus, SessionGraphStatusResponse } from "../../../src/types";
import { active } from "../06/S2/cases";

export const title = "超长中文项目目录名".repeat(28);
export const path = "C:\\Users\\example-user\\Projects\\" + title + "\\deeply\\nested\\" + "subdirectory".repeat(32) + ".tsx";
export const hub = "example-hub-" + "remote".repeat(48);
export const peer: PeerStatusSummary = {
  id: "codex", display_name: hub, online: false, active_sessions: 0, queued_deliveries: 0,
  harness_kind: "remote", capabilities: [], description: "", endpoint: { kind: "local" },
  permissions: { can_be_called: true, can_initiate: true, allow_new_session: true, allow_reuse_session: true,
    allowed_callers: null, max_autonomous_hops: 1, debounce_ms: 0 },
};
export const noteId = "sample-note-" + "example".repeat(48);
export const sources = Array.from({ length: 15 }, (_, i) => ({
  source: hub + i, display_name: hub + i, root_path: path, available: true,
  session_count: i + 1, total_bytes: 1024, workspaces_sample: [path],
}));
export const progress = {
  ...active.progress, current_workspace: path, current_source: hub,
  per_source: sources.map(({ source }) => ({ source, discovered: 4, processed: 2, entries: 3, status: "parsing" })),
};
export const status: SessionGraphStatusResponse = {
  operation: "status", indexed: true, schemaVersion: 7, indexPath: path, sessions: 1, entries: 1,
  liveSessions: 0, digests: 1, workspaces: 1, bytes: 1024, indexedAt: 1700000000,
  bySource: [{ source: hub, sessions: 1, entries: 1, digests: 1 }],
};
export const note = {
  id: noteId, scope: "global", type: "reference", content: path, title, etag: "first", stale: true, staleness_days: 1,
} as const;
export const vault = {
  notes: [note, { ...note, id: noteId + "-2", title: "", staleness_days: 2 }], total: 2,
  etag: "initial", indexLines: 160, indexBytes: 25001, memory_md: path, warnings: [],
};
export function goalDetail(state: GoalStatus, tasks: GoalTaskStatus[], time = 1700000000): GoalDetail {
  return {
    goal: {
      id: "example-goal", title: title + hub, description: path, acceptance: title, workspace_path: path,
      canonical_workspace: path, origin_peer: "human", room_id: "example-room", status: state,
      callback_mode: "notify", lease_timeout_secs: 120, created_at: time, updated_at: time,
    },
    tasks: tasks.map((status, i) => ({
      id: "task-" + i, key: "step-" + i, goal_id: "example-goal", title: title + hub, instruction: path,
      assignee_peer: "codex", workspace_path: path, blocked_by: [], status, verify_cmd: "sample-check",
      question: title, verify_output: path, attempt: 1, retry_count: 1, created_at: time, updated_at: time,
    })),
    recent_events: [{ id: "first", goal_id: "example-goal", kind: "created", detail: path, created_at: time }],
  };
}
