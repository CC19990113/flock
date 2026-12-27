import type { GoalAttentionPayload, GoalDetail } from "./types";

// Claims, bindings and lease changes can update a task without touching its goal.
function updated(detail: GoalDetail) {
  return detail.tasks.reduce((latest, task) => Math.max(latest, task.updated_at ?? 0),
    detail.goal.updated_at ?? 0);
}

function preferCurrent(current: GoalDetail, incoming: GoalDetail, snapshot: boolean) {
  if (current.goal.status === "completed" || current.goal.status === "cancelled") {
    if (incoming.goal.status !== current.goal.status) return true;
  }
  // Attempts and retry counts never decrease, even when timestamps tie
  // and a compact or heavily updated snapshot has no shared event.
  if (incoming.tasks.some((task, i) => {
    const old = current.tasks[i];
    return old?.id === task.id && (task.attempt < old.attempt || task.retry_count < old.retry_count);
  })) return true;
  // Both list and detail are newest-first (created_at, then SQLite rowid).
  // A shared event orders transitions even within a single millisecond.
  const head = current.recent_events[0]?.id;
  const next = incoming.recent_events[0]?.id;
  if (head !== next) {
    if (next && current.recent_events.some(e => e.id === next)) return true;
    if (head && incoming.recent_events.some(e => e.id === head)) return false;
  }
  const delta = updated(incoming) - updated(current);
  if (delta !== 0) return delta < 0;
  // Polls also carry lock-holder changes caused solely by other goals.
  return !snapshot && head === next && incoming.goal.status === current.goal.status &&
    incoming.tasks.length === current.tasks.length && incoming.tasks.every((task, i) => {
      const old = current.tasks[i];
      return old?.id === task.id && old.status === task.status && old.attempt === task.attempt &&
        old.worker_session_id === task.worker_session_id && old.lease_expires_at === task.lease_expires_at;
    });
}

// Keep recent duplicate protection across snapshots without retaining every
// removed goal ID or notification message for the lifetime of the desktop.
const HISTORY_LIMIT = 512;

function trimHistory(history: Set<string> | Map<string, string>) {
  if (history.size <= HISTORY_LIMIT) return;
  const oldest = history.keys().next();
  if (!oldest.done) history.delete(oldest.value);
}

// One instance per desktop scope. Keep the latest accepted rows synchronously
// so two WS events in the same React batch observe one another.
export function createGoalSync() {
  let rows: GoalDetail[] = [];
  const deleted = new Set<string>();
  const notices = new Map<string, string>();

  function upsert(detail: GoalDetail) {
    const id = detail.goal.id;
    if (deleted.has(id)) return;
    const index = rows.findIndex(row => row.goal.id === id);
    if (index !== -1 && preferCurrent(rows[index], detail, false)) return;
    rows = index < 0 ? [detail, ...rows] : rows.map((row, i) => i === index ? detail : row);
    return rows;
  }

  function snapshot(incoming: GoalDetail[]) {
    const previous = new Map(rows.map(row => [row.goal.id, row]));
    rows = incoming.filter(row => !deleted.has(row.goal.id)).map(row => {
      const old = previous.get(row.goal.id);
      return old && preferCurrent(old, row, true) ? old : row;
    });
    return rows;
  }

  function remove(id: string) {
    deleted.delete(id);
    deleted.add(id);
    trimHistory(deleted);
    notices.delete(id);
    const removed = rows.find(row => row.goal.id === id);
    removed?.tasks.forEach(task => notices.delete(task.id));
    rows = rows.filter(row => row.goal.id !== id);
    return rows;
  }

  function acceptAttention(event: GoalAttentionPayload) {
    if (deleted.has(event.goal_id)) return false;
    const row = rows.find(item => item.goal.id === event.goal_id);
    const task = row?.tasks.find(item => item.id === event.task_id);
    if (row) {
      if (row.goal.status === "cancelled") return false;
      if (event.kind === "pending_approval" || event.kind === "completed") {
        if (event.kind !== row.goal.status) return false;
      } else if (event.task_id && task?.status !== event.kind &&
        // Host approval can block a running session before its task ends.
        !(event.kind === "needs_review" && task?.status === "running")) {
        return false;
      }
    }
    const key = event.task_id ?? event.goal_id;
    const version = [event.kind, task?.attempt, task?.retry_count, event.message].join("|");
    if (notices.get(key) === version) return false;
    notices.delete(key);
    notices.set(key, version);
    trimHistory(notices);
    return true;
  }

  return { upsert, snapshot, remove, acceptAttention };
}

// Header and attention controls for the same goal share a single write.
export function createGoalActions(onChange: (pending: Set<string>) => void) {
  const pending = new Set<string>();
  return async (id: string, action: () => Promise<void>) => {
    if (pending.has(id)) return;
    pending.add(id);
    onChange(new Set(pending));
    try {
      await action();
    } finally {
      pending.delete(id);
      onChange(new Set(pending));
    }
  };
}
