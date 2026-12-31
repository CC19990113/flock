import type { Goal, GoalTask, Room, RoomApproval } from "../../types";

// The desktop supplies display-safe text for one room. Never forward whole records to the view.
export interface MobileProject {
  room: Pick<Room, "id" | "title" | "archived">;
  goals: readonly {
    goal: Pick<Goal, "id" | "room_id" | "title" | "status">;
    tasks: readonly Pick<GoalTask,
      "id" | "goal_id" | "title" | "status" | "question" | "pending_answer" | "updated_at">[];
  }[];
  approvals: readonly Pick<RoomApproval,
    "id" | "room_id" | "peer_id" | "title" | "detail" | "source" | "kind" | "status" |
    "created_at" | "resolved_at" | "scope">[];
}

export type AnswerTarget = {
  kind: "answer"; roomId: string; goalId: string; taskId: string; updatedAt: number;
};
export type ApprovalTarget = {
  kind: "approve"; roomId: string; approvalId: string; createdAt: number;
};

export type MobileItem =
  | { target: AnswerTarget; title: string; goalTitle: string; question: string }
  | { target: ApprovalTarget; title: string; detail: string; peer: string;
      source: RoomApproval["source"]; kind: RoomApproval["kind"] };

export function projectMobile({ room, goals, approvals }: MobileProject) {
  const items: MobileItem[] = [];
  const progress = goals.filter(({ goal }) => goal.room_id === room.id).map(({ goal, tasks }) => {
    const own = tasks.filter(task => task.goal_id === goal.id);
    for (const task of own) {
      if (!room.archived && (goal.status === "active" || goal.status === "needs_attention") &&
          task.status === "needs_input" && task.question?.trim() && task.pending_answer == null) {
        items.push({
          target: { kind: "answer", roomId: room.id, goalId: goal.id, taskId: task.id, updatedAt: task.updated_at },
          title: task.title, goalTitle: goal.title, question: task.question,
        });
      }
    }
    return {
      id: goal.id, title: goal.title, status: goal.status,
      done: own.filter(task => task.status === "done").length, total: own.length,
    };
  });
  for (const approval of approvals) {
    if (room.archived || approval.room_id !== room.id || approval.status !== "pending" ||
        approval.resolved_at != null || approval.scope === "session") continue;
    items.push({
      target: { kind: "approve", roomId: room.id, approvalId: approval.id, createdAt: approval.created_at },
      title: approval.title, detail: approval.detail, peer: approval.peer_id,
      source: approval.source, kind: approval.kind,
    });
  }
  // Conflicting rows cannot identify a single pending operation.
  const unique = new Map<string, MobileItem | null>();
  for (const item of items) {
    const { target } = item;
    const key = target.kind === "approve"
      ? JSON.stringify(["approve", target.approvalId])
      : JSON.stringify(["answer", target.goalId, target.taskId]);
    unique.set(key, unique.has(key) ? null : item);
  }
  return {
    title: room.title,
    goals: progress,
    items: [...unique.values()].filter((item): item is MobileItem => item !== null),
  };
}

export type MobileBoard = ReturnType<typeof projectMobile>;
