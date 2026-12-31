import { projectMobile, type MobileBoard, type MobileItem, type MobileProject } from "./project";
import type { MobileCommand, MobileOnline, MobileReceipt, MobileUpdate, TrustedMobilePort } from "./port";

export const MAX_REPLY = 500;
type Receipt = MobileReceipt | "unknown";
type Outcome = "sending" | Receipt;
type Result = Receipt | "invalid" | "duplicate";

function requestKey(target: MobileItem["target"]) {
  return target.kind === "answer"
    ? JSON.stringify([target.kind, target.roomId, target.goalId, target.taskId, target.updatedAt])
    : JSON.stringify([target.kind, target.roomId, target.approvalId, target.createdAt]);
}

function validTarget(target: MobileItem["target"]) {
  if (target.kind === "answer") {
    return target.goalId.trim() && target.taskId.trim() && Number.isSafeInteger(target.updatedAt);
  }
  return target.approvalId.trim() && Number.isSafeInteger(target.createdAt);
}

function permissions(update: MobileOnline, board: MobileBoard, now: number) {
  const deadlines = new Map<string, number>();
  for (const grant of update.grants) {
    const key = requestKey(grant.target);
    // Duplicate grants cannot establish an unambiguous deadline.
    deadlines.set(key, deadlines.has(key) ? 0 : grant.expiresAt);
  }
  const allowed = new Set<MobileItem>();
  let deadline = update.expiresAt;
  for (const item of board.items) {
    if (!validTarget(item.target) || !item.title.trim()) continue;
    if ("detail" in item && (!item.detail.trim() || !item.peer.trim())) continue;
    const expiresAt = deadlines.get(requestKey(item.target)) ?? 0;
    if (!Number.isSafeInteger(expiresAt) || expiresAt <= now) continue;
    allowed.add(item);
    deadline = Math.min(deadline, expiresAt);
  }
  return { allowed, deadline };
}

type Source = { project: MobileProject } | { roomId: string; port: TrustedMobilePort };
interface View {
  board: MobileBoard | null;
  revision?: number;
  allowed?: ReadonlySet<MobileItem>;
  outcomes?: ReadonlyMap<MobileItem, Outcome>;
  notice?: Receipt;
  status: "readonly" | "expired" | MobileUpdate["state"];
}

export function createMobileControl(source: Source) {
  const live = "port" in source ? { port: source.port, roomId: source.roomId } : undefined;
  const port = live?.port;
  const attempts = new Map<string, { outcome: Outcome }>();
  const listeners = new Set<() => void>();
  let connection = 0;
  let latest = -1;
  let invalidThrough = -1;
  let disconnect: (() => void) | undefined;

  let timer: ReturnType<typeof setTimeout> | undefined;
  function read(): View {
    try {
      return readSnapshot();
    } catch {
      invalidThrough = latest;
      return { status: "offline", board: null };
    }
  }

  function readSnapshot(): View {
    if ("project" in source) return { status: "readonly", board: projectMobile(source.project) };
    if (!live) return { status: "unauthorized", board: null };
    const update = live.port.read();
    if (update.state !== "online") {
      invalidThrough = latest;
      return { status: update.state, board: null };
    }
    if (!live.roomId.trim() || update.project.room.id !== live.roomId) {
      return { status: "unauthorized", board: null };
    }
    if (!Number.isSafeInteger(update.revision) || update.revision < 0 || update.revision < latest) {
      return { status: "unauthorized", board: null };
    }
    latest = update.revision;
    const now = Date.now();
    const remaining = update.expiresAt - now;
    if (!Number.isSafeInteger(update.expiresAt) || remaining <= 0) {
      invalidThrough = latest;
      return { status: "expired", board: null };
    }
    if (update.revision <= invalidThrough) return { status: "unauthorized", board: null };
    const board = projectMobile(update.project);
    const { allowed, deadline } = permissions(update, board, now);
    if (listeners.size) timer = setTimeout(refresh, Math.min(deadline - now, 2_147_483_647));
    const outcomes = new Map<MobileItem, Outcome>();
    const pending = new Set<string>();
    for (const item of board.items) {
      const key = requestKey(item.target);
      pending.add(key);
      const attempt = attempts.get(key);
      if (attempt) {
        outcomes.set(item, attempt.outcome);
        allowed.delete(item);
      }
    }
    for (const key of attempts.keys()) if (!pending.has(key)) attempts.delete(key);
    return { status: "online", revision: update.revision, board, allowed, outcomes };
  }

  let view = read();
  function publish(next: View) {
    if (!next.board) {
      connection++;
      for (const [key, attempt] of attempts) {
        if (attempt.outcome === "sending") attempts.set(key, { outcome: "unknown" });
      }
    }
    view = next;
    listeners.forEach(notify => notify());
  }

  function refresh() {
    clearTimeout(timer);
    publish(read());
  }

  function subscribe(notify: () => void) {
    listeners.add(notify);
    if (listeners.size === 1 && port) {
      try {
        disconnect = port.subscribe(refresh);
        // Cover any changes between render and subscription.
        clearTimeout(timer);
        view = read();
      } catch {
        view = { status: "offline", board: null };
      }
    }
    return () => {
      listeners.delete(notify);
      if (!listeners.size) {
        clearTimeout(timer);
        disconnect?.();
      }
    };
  }

  async function submit(item: MobileItem, kind: "answer" | "approve", text = ""): Promise<Result> {
    if (!port || !view.board || item.target.kind !== kind) return "denied";
    const key = requestKey(item.target);
    if (attempts.has(key)) return "duplicate";
    if (!view.board.items.includes(item)) return "denied";
    clearTimeout(timer);
    const current = read();
    if (!current.board || current.revision === undefined) {
      publish(current);
      return "denied";
    }
    const fresh = current.board.items[view.board.items.indexOf(item)];
    if (current.revision !== view.revision) {
      publish(current);
      return "stale";
    }
    if (!fresh || JSON.stringify(fresh) !== JSON.stringify(item)) {
      // The host changed the request without advancing the revision. Require a fresh grant.
      invalidThrough = latest;
      publish({ status: "unauthorized", board: null });
      return "stale";
    }
    if (!view.allowed?.has(item)) return "denied";
    if (!current.allowed?.has(fresh)) {
      publish(current);
      return "denied";
    }
    const { target } = fresh;
    const reply = text.trim();
    if (target.kind === "answer" && (!reply || reply.length > MAX_REPLY)) return "invalid";
    const revision = current.revision;
    const command: MobileCommand = target.kind === "approve"
      ? { revision, target, request: { decision: "approve", scope: "once" } }
      : { revision, target, request: { action: "answer", task_id: target.taskId, text: reply } };
    const started = connection;
    const attempt: { outcome: Outcome } = { outcome: "sending" };
    attempts.set(key, attempt);
    try {
      const result = port.commit(command);
      refresh();
      const receipt = await result;
      attempt.outcome = receipt === "applied" || receipt === "denied" ||
        receipt === "expired" || receipt === "stale" ? receipt : "unknown";
    } catch {
      // The desktop may already have committed. Do not retry an uncertain write.
      attempt.outcome = "unknown";
    }
    if (started !== connection) return "unknown";
    clearTimeout(timer);
    const next = read();
    // A synchronous desktop push can remove the row before its receipt arrives.
    if (next.board && !attempts.has(key)) next.notice = attempt.outcome;
    publish(next);
    return attempt.outcome;
  }

  function getSnapshot(): View {
    // A detached panel receives neither expiry timers nor desktop events.
    // Recheck before rendering again, retaining a stable snapshot between changes.
    if (port && !listeners.size) {
      const next = read();
      if (next.status !== view.status || next.revision !== view.revision ||
          next.allowed?.size !== view.allowed?.size) publish(next);
    }
    return view;
  }

  return {
    getSnapshot,
    subscribe,
    answer: (item: MobileItem, text: string) => submit(item, "answer", text),
    approve: (item: MobileItem) => submit(item, "approve"),
  };
}

export type MobileControl = ReturnType<typeof createMobileControl>;
