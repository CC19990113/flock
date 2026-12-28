import type { GoalAttentionPayload, GoalDetail } from "./types";

function validId(id: unknown): id is string {
  return typeof id === "string" && id.trim().length > 0;
}

export function validGoalDetail(detail: GoalDetail) {
  if (!validId(detail?.goal?.id) || !Array.isArray(detail.tasks) ||
      !Array.isArray(detail.recent_events) || !detail.recent_events.every(event => validId(event?.id))) {
    return false;
  }
  const ids = new Set<string>();
  for (const task of detail.tasks) {
    if (!validId(task?.id) || ids.has(task.id)) return false;
    ids.add(task.id);
  }
  return true;
}

function preferCurrent(current: GoalDetail, incoming: GoalDetail, snapshot: boolean) {
  if (current.goal.status === "completed" || current.goal.status === "cancelled") {
    if (incoming.goal.status !== current.goal.status) return true;
  }
  // Attempts and retry counts never decrease, even when timestamps tie
  // and a compact or heavily updated snapshot has no shared event.
  const byId = new Map(current.tasks.map(task => [task.id, task]));
  if ((incoming.goal.updated_at ?? 0) < (current.goal.updated_at ?? 0)) return true;
  if (incoming.tasks.some(task => {
    const old = byId.get(task.id);
    return old && (task.attempt < old.attempt || task.retry_count < old.retry_count ||
      (task.updated_at ?? 0) < (old.updated_at ?? 0));
  })) return true;
  // Both list and detail are newest-first (created_at, then SQLite rowid).
  // A shared event orders transitions even within a single millisecond.
  const head = current.recent_events[0]?.id;
  const next = incoming.recent_events[0]?.id;
  if (head !== next) {
    if (next && current.recent_events.some(e => e.id === next)) return true;
    if (head && incoming.recent_events.some(e => e.id === head)) return false;
  }
  // A poll also refreshes annotations from other goals. Suppress only identical
  // pushes, including the prompt, retry count, output and lock information.
  return !snapshot && head === next && JSON.stringify(incoming) === JSON.stringify(current);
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
    if (!validGoalDetail(detail)) return;
    const id = detail.goal.id;
    if (deleted.has(id)) return;
    const index = rows.findIndex(row => row.goal.id === id);
    if (index !== -1 && preferCurrent(rows[index], detail, false)) return;
    rows = index < 0 ? [detail, ...rows] : rows.map((row, i) => i === index ? detail : row);
    return rows;
  }

  function snapshot(incoming: GoalDetail[]) {
    if (!Array.isArray(incoming)) return rows;
    const previous = new Map(rows.map(row => [row.goal.id, row]));
    const next = new Map<string, GoalDetail>();
    for (const row of incoming) {
      const id = row?.goal?.id;
      if (!validId(id) || deleted.has(id)) continue;
      const old = next.get(id) ?? previous.get(id);
      if (!validGoalDetail(row)) {
        if (old) next.set(id, old);
        continue;
      }
      next.set(id, old && preferCurrent(old, row, true) ? old : row);
    }
    rows = [...next.values()];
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
