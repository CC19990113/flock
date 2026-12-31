import type { GoalDetail, GoalControlRequest, ResolveRoomApprovalRequest, RoomApproval } from "../../types";
import type { InboxItem, InboxSources } from "./model";

export interface InboxModel extends InboxSources {
  online: boolean;
  paused: boolean;
  sleeping: boolean;
  authSyncing: boolean;
  reconnecting: boolean;
  showWebUnlockCard: boolean;
  failedReads: readonly string[];
  handleControlGoal?: (id: string, request: GoalControlRequest) => Promise<void>;
  handleResolveApproval?: (id: string, request: ResolveRoomApprovalRequest) => Promise<RoomApproval>;
}

export interface Decision {
  readonly type: "room" | "plan" | "answer" | "review" | "retry";
  readonly item: InboxItem;
  readonly detail: string;
  readonly group: string;
  readonly revision: string;
  readonly submissionId: string;
}

export function decisionFor(model: InboxModel, item: InboxItem): Decision | undefined {
  if (!model.online || model.sleeping || model.paused || model.authSyncing || model.reconnecting ||
    model.showWebUnlockCard) return;

  if (item.source === "approval") {
    if (!model.handleResolveApproval || model.failedReads.includes("rooms")) return;
    const requests = model.approvals.filter(a => a.id === item.approvalId);
    if (requests.length !== 1) return;
    const row = requests[0];
    if (!row || row.status !== "pending" || row.resolved_at != null || row.room_id !== item.target.roomId ||
      (row.source !== "mcp" && row.source !== "codex_rpc") ||
      !["command", "file_change", "permissions", "custom"].includes(row.kind) || !row.detail.trim()) return;
    return {
      type: "room", item, group: item.key, submissionId: item.key,
      detail: `@${row.peer_id} · ${row.source} / ${row.kind}\n${row.detail}`,
      revision: JSON.stringify([item.key, row.room_id, row.peer_id, row.session_id, row.created_at,
        row.kind, row.source, row.title, row.detail, row.payload_json]),
    };
  }

  if (item.source !== "goal" || !model.handleControlGoal || model.failedReads.includes("goals")) return;
  const { goalId, taskId } = item.target;
  const goals = model.goals.filter(d => d.goal.id === goalId);
  if (goals.length !== 1) return;
  const { goal, tasks } = goals[0];
  const group = JSON.stringify(["goal", goalId]);
  if (!taskId) {
    if (goal.status !== "pending_approval" || tasks.some(t => t.loop)) return;
    const plan = tasks.map(t => [t.title + " · @" + t.assignee_peer, t.instruction, t.verify_cmd].filter(Boolean).join("\n"));
    const detail = [goal.description, goal.acceptance, ...plan].filter(Boolean).join("\n\n");
    return { type: "plan", item, group, detail, submissionId: item.key, revision: JSON.stringify([goal, tasks]) };
  }

  if (goal.status !== "active" && goal.status !== "needs_attention" && goal.status !== "failed") return;
  const matching = tasks.filter(t => t.id === taskId);
  if (matching.length !== 1) return;
  const task = matching[0];
  if (task.goal_id !== goalId || task.loop) return;
  const type = task.status === "needs_input" && task.question?.trim() && !task.pending_answer ? "answer"
    : task.status === "needs_review" ? "review" : task.status === "failed" ? "retry" : null;
  if (!type) return;
  const detail = type === "answer" ? task.question! : task.verify_output || task.summary || task.instruction;
  const revision = JSON.stringify([item.key, goal.status, goal.title, goal.room_id,
    task.status, task.attempt, task.retry_count, task.updated_at, task.title, task.assignee_peer,
    task.instruction, task.verify_cmd, task.question, task.summary, task.verify_output, task.dispatch_message_id]);
  const submissionId = JSON.stringify([item.key, type, task.attempt, task.retry_count, task.updated_at]);
  return { type, item, detail, group, revision, submissionId };
}

export type InboxInput = { action: "approve" | "deny" | "retry" } | { action: "answer"; text: string };
export type Outcome = "busy" | "changed" | "invalid" | "submitted" | "failed" | "unconfirmed";

interface InboxReader {
  listRoomApprovals(roomId: string, status: "pending"): Promise<RoomApproval[]>;
  getGoal(id: string): Promise<GoalDetail>;
}

function goalRequest(type: Decision["type"], taskId: string | undefined, input: InboxInput): GoalControlRequest | undefined {
  if (type === "plan" && !taskId && input.action === "approve") return { action: "approve" };
  if (!taskId) return;
  if (type === "answer" && input.action === "answer" && input.text.trim()) {
    return { action: "answer", task_id: taskId, text: input.text.trim() };
  }
  if (type === "review" && input.action === "approve") return { action: "approve", task_id: taskId };
  if (type === "retry" && input.action === "retry") return { action: "retry", task_id: taskId };
}

// A late read must never continue into a write. An in-flight write retains its lock.
function readWithDeadline<T>(read: Promise<T>) {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Inbox read timed out")), 30_000);
    void read.then(resolve, reject).finally(() => clearTimeout(timer));
  });
}

function matches(model: InboxModel | undefined, expected: Decision) {
  const now = model && decisionFor(model, expected.item);
  return now?.type === expected.type && now.revision === expected.revision;
}

export function createInboxWriter() {
  const active = new Set<string>();
  // Keep only recent IDs. Never retain prompts, request details or results in the writer.
  const submitted = new Set<string>();
  function remember(id: string) {
    submitted.add(id);
    if (submitted.size > 256) submitted.delete(submitted.values().next().value!);
  }

  async function submit(
    decision: Decision, input: InboxInput, current: () => InboxModel | undefined, reader: InboxReader,
  ): Promise<Outcome> {
    const { item, group, submissionId } = decision;
    if (active.has(group)) return "busy";
    if (submitted.has(submissionId) || !matches(current(), decision)) return "changed";
    active.add(group);
    try {
      if (item.source === "goal") {
        const { goalId, taskId } = item.target;
        const request = goalRequest(decision.type, taskId, input);
        if (!request) return "invalid";
        const goal = await readWithDeadline(reader.getGoal(goalId));
        const live = current();
        if (!live?.handleControlGoal || !matches(live, decision) || !matches({ ...live, goals: [goal] }, decision)) {
          return "changed";
        }
        await live.handleControlGoal(goalId, request);
        remember(submissionId);
        return "submitted";
      }
      if (item.source !== "approval" || (input.action !== "approve" && input.action !== "deny")) return "invalid";
      const approvals = await readWithDeadline(reader.listRoomApprovals(item.target.roomId, "pending"));
      const live = current();
      if (!live?.handleResolveApproval || !matches(live, decision) || !matches({ ...live, approvals }, decision)) {
        return "changed";
      }
      const result = await live.handleResolveApproval(item.approvalId, { decision: input.action, scope: "once" });
      remember(submissionId);
      return result?.id === item.approvalId && result.room_id === item.target.roomId &&
        (result.scope == null || result.scope === "once") &&
        result.status === (input.action === "approve" ? "approved" : "denied")
        ? "submitted" : "unconfirmed";
    } catch {
      return "failed";
    } finally {
      active.delete(group);
    }
  }

  return { submit };
}
