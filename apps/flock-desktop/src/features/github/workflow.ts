import { isNewer, type CiCheck, type CiEvent, type CiFailure } from "./ci";
import type { CreateGoalRequest, GoalDetail } from "../../types";
import {
  matchGoal, planIssue, type GitHubIssue, type GoalBinding, type IssuePlan, type IssueTarget,
} from "./plan";

export interface BranchRef {
  branch: string;
  head: string;
  pr?: number;
}

export interface GitHubInput {
  issue: GitHubIssue;
  target: IssueTarget;
  ref: BranchRef;
  goal?: GoalDetail;
}

interface Scope {
  id: string;
  repo: string;
  issue: number;
}

export type PlanAction = Scope & { kind: "plan"; request: CreateGoalRequest };
interface LinkedAction extends Scope, BranchRef {
  goalId: string;
  taskId: string;
}

export type PublishAction = LinkedAction & {
  kind: "create-pr" | "update-pr";
  title: string;
  body: string;
};

export const MAX_REPAIRS = 2;

interface FailedRun extends LinkedAction {
  pr: number;
  run: number;
  failure: CiFailure;
}

export type RepairAction = FailedRun & { kind: "repair"; attempt: number };
export type TodoAction = FailedRun & { kind: "todo"; reason: "limit" | "unconfirmed"; attempts: number };
export type GitHubAction = PlanAction | PublishAction | RepairAction | TodoAction;

export interface GitHubPorts {
  /** Pure host policy, checked again on execution. No grant is implied by a connected port. */
  authorize?: (action: GitHubAction) => boolean;
  createGoal?: (action: PlanAction) => Promise<GoalDetail>;
  publish?: (action: PublishAction) => Promise<{ number: number }>;
  addTodo?: (action: TodoAction) => Promise<void>;
  repairAndRecheck?: (action: RepairAction) => Promise<{ head: string; run: number }>;
}

export interface GitHubSnapshot {
  plan: IssuePlan;
  ref: Readonly<BranchRef>;
  binding?: GoalBinding;
  pending?: boolean;
  published?: boolean;
  problem?: "unconfirmed";
  ci?: CiCheck;
  attempts: number;
  handedOff?: boolean;
  repairUnconfirmed?: boolean;
}

function validRevision({ head, pr }: BranchRef) {
  return !!head && !/\s/.test(head) && (pr === undefined || (Number.isSafeInteger(pr) && pr > 0));
}

/** One selected Issue and branch. The project owns the instance across React renders. */
export class GitHubWorkflow {
  private state: GitHubSnapshot;
  private readonly seen = new Set<string>();
  private previousHeadRun = 0;
  private earlyChecks?: Map<string, { eventId: string; check: CiCheck }>;
  private readonly listeners = new Set<() => void>();

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  private update(patch: Partial<GitHubSnapshot>) {
    this.state = { ...this.state, ...patch };
    for (const notify of this.listeners) notify();
  }

  constructor(input: GitHubInput, private readonly ports: GitHubPorts = {}) {
    const plan = planIssue(input.issue, input.target);
    const binding = input.goal && matchGoal(plan, input.goal);
    if (input.goal && !binding) throw new RangeError("Unmatched Goal");
    const { branch, head, pr } = input.ref;
    if (!validRevision(input.ref) || branch.startsWith("-") || branch.endsWith(".")
      || branch === "@" || branch === "HEAD" || branch.includes("..") || branch.includes("@{")
      || /[\s\x00-\x1f\x7f~^:?*\\[]/.test(branch)
      || branch.split("/").some(part => !part || part.startsWith(".") || part.endsWith(".lock"))) {
      throw new RangeError("Invalid branch reference");
    }
    this.state = { plan, ref: { branch, head, pr }, binding, attempts: 0 };
  }

  getSnapshot = (): Readonly<GitHubSnapshot> => this.state;

  /** Compare against the head observed before the host started resolving this branch. */
  syncRef(expectedHead: string, next: BranchRef): boolean {
    const { ref, pending, problem, handedOff, repairUnconfirmed } = this.state;
    if (pending || problem || handedOff || repairUnconfirmed || !validRevision(next)
      || expectedHead !== ref.head || next.branch !== ref.branch
      || (ref.pr && next.pr !== ref.pr) || (next.head === ref.head && next.pr === ref.pr)) return false;
    this.previousHeadRun = this.state.ci?.run ?? this.previousHeadRun;
    this.update({
      ref: { branch: next.branch, head: next.head, pr: next.pr },
      published: false, ci: undefined,
    });
    return true;
  }

  ingest(event: CiEvent): boolean {
    const { plan, ref, ci } = this.state;
    if (this.state.repairUnconfirmed || !ref.pr || event.repo.toLowerCase() !== plan.repo || event.pr !== ref.pr
      || event.branch !== ref.branch || event.run <= this.previousHeadRun
      || this.seen.has(event.eventId) || !isNewer(event, ci)) return false;
    const check: CiCheck = event.status === "failed"
      ? { run: event.run, status: event.status, failure: { ...event.failure } }
      : { run: event.run, status: event.status };
    if (event.head !== ref.head) {
      // A repair can trigger CI before the port has returned its new head.
      const early = this.earlyChecks?.get(event.head);
      if (this.earlyChecks && early?.eventId !== event.eventId && isNewer(event, early?.check)) {
        this.earlyChecks.set(event.head, { eventId: event.eventId, check });
      }
      return false;
    }
    this.seen.add(event.eventId);
    this.update({ ci: check });
    return true;
  }

  syncGoal(detail: GoalDetail): boolean {
    const { plan, binding } = this.state;
    const next = matchGoal(plan, detail);
    if (!next || this.state.pending && !binding) return false;
    if (binding && (binding.goalId !== next.goalId || binding.taskId !== next.taskId
      || next.taskUpdated < binding.taskUpdated || next.goalUpdated < binding.goalUpdated
      || (next.taskUpdated === binding.taskUpdated && next.goalUpdated === binding.goalUpdated))) return false;
    this.update({ binding: next });
    return true;
  }

  get action(): GitHubAction | undefined {
    if (this.state.problem || this.state.handedOff) return;
    const { plan, ref, binding, published } = this.state;
    const scope = { repo: plan.repo, issue: plan.number };
    if (!binding) {
      const id = JSON.stringify(["plan", plan.key, plan.request.workspace_path]);
      return { kind: "plan", id, ...scope, request: plan.request };
    }
    if (binding.status !== "done" || !["active", "completed"].includes(binding.goalStatus)) return;
    const { goalId, taskId } = binding;
    const { ci, attempts } = this.state;
    const linked = { ...scope, ...ref, goalId, taskId };
    const key = [plan.key, goalId, taskId, ref.branch, ref.head, ref.pr];
    if (ci?.status === "failed" && ref.pr) {
      const failed = { ...linked, pr: ref.pr, run: ci.run, failure: ci.failure };
      if (attempts >= MAX_REPAIRS || this.state.repairUnconfirmed) {
        const id = JSON.stringify(["todo", ...key]);
        const reason = this.state.repairUnconfirmed ? "unconfirmed" : "limit";
        return { ...failed, kind: "todo", id, reason, attempts };
      }
      const id = JSON.stringify(["repair", ...key, ci.run]);
      return { ...failed, kind: "repair", id, attempt: attempts + 1 };
    }
    if (published || ci?.status === "running") return;
    const kind = ref.pr ? "update-pr" : "create-pr";
    return {
      ...linked, kind, id: JSON.stringify([kind, ...key]),
      title: plan.request.tasks[0].title, body: `Closes #${plan.number}`,
    };
  }

  availability(id: string) {
    return this.check(id, this.action);
  }

  private check(id: string, action: GitHubAction | undefined) {
    if (this.state.pending) return "busy";
    if (!action || action.id !== id) return "stale";
    const port = action.kind === "plan" ? this.ports.createGoal
      : action.kind === "todo" ? this.ports.addTodo
      : action.kind === "repair" ? this.ports.repairAndRecheck : this.ports.publish;
    if (!port) return "offline";
    try {
      return this.ports.authorize?.(action) === true ? "ready" : "denied";
    } catch {
      return "denied";
    }
  }

  async run(id: string) {
    const action = this.action;
    const access = this.check(id, action);
    if (!action || access !== "ready") {
      // The host may have revoked access between render and click.
      if (access === "denied" || access === "offline") this.update({});
      return access;
    }
    this.update({ pending: true });
    try {
      if (action.kind === "plan") {
        const binding = matchGoal(this.state.plan, await this.ports.createGoal!(action));
        if (!binding) throw new Error("Unmatched Goal");
        this.state = { ...this.state, binding };
      } else if (action.kind === "todo") {
        await this.ports.addTodo!(action);
        this.state = { ...this.state, handedOff: true };
      } else if (action.kind === "repair") {
        this.earlyChecks = new Map();
        const { head, run } = await this.ports.repairAndRecheck!(action);
        if (!head || /\s/.test(head) || !Number.isSafeInteger(run) || run <= action.run) {
          throw new Error("Invalid recheck receipt");
        }
        const { ci, ref } = this.state;
        const early = this.earlyChecks.get(head);
        let result: CiCheck = { run, status: "running" };
        if (head === ref.head && ci && ci.run >= run) result = ci;
        if (early && early.check.run >= run && !this.seen.has(early.eventId)) {
          result = early.check;
          this.seen.add(early.eventId);
        }
        this.state = {
          ...this.state, attempts: action.attempt, ref: { ...ref, head }, ci: result,
        };
      } else {
        const { number } = await this.ports.publish!(action);
        if (!Number.isSafeInteger(number) || number < 1 || (action.pr && number !== action.pr)) {
          throw new Error("Invalid PR receipt");
        }
        this.state = { ...this.state, ref: { ...this.state.ref, pr: number }, published: true };
      }
      return "done";
    } catch {
      // A rejected write may have reached the host. Require reconciliation first.
      this.state = action.kind === "repair"
        ? { ...this.state, attempts: action.attempt, repairUnconfirmed: true,
          // A same-head pass can arrive while the repair receipt is outstanding.
          ci: { run: action.run, status: "failed", failure: action.failure } }
        : { ...this.state, problem: "unconfirmed" };
      return "failed";
    } finally {
      this.earlyChecks = undefined;
      this.update({ pending: false });
    }
  }
}
