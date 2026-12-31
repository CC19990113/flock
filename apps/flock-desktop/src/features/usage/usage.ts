import type {
  ChatMessage, DeliveryRecord, Goal, GoalTask, Room, RoomTokenUsageSummary, TokenUsage, WorktreeRecord,
} from "../../types";

type Tree = Pick<WorktreeRecord, "id" | "room_id" | "repo_root">;
type Message = Pick<ChatMessage,
  "id" | "room_id" | "from_peer" | "from_session" | "reply_to" | "created_at" | "token_usage">;
type Delivery = Pick<DeliveryRecord,
  "id" | "message_id" | "room_id" | "target_peer" | "target_session" | "status" | "model">;

/** One trusted, message-level charge or estimate. No inference from token totals. */
export interface UsageCost {
  currency: string;
  micros: number;
  estimated: boolean;
}

interface PullRequest {
  repo_root: string;
  number: number;
  merged_at: number | null;
}

export interface UsageReceipt {
  room_id: string;
  message_id: string;
  receipt_id: string;
  model?: string | null;
  cost?: UsageCost | null;
  pullRequests?: readonly PullRequest[];
}

interface UsageGoal {
  goal: Pick<Goal, "id" | "room_id">;
  tasks: readonly Pick<GoalTask,
    "id" | "key" | "goal_id" | "dispatch_message_id" | "assignee_peer" | "worker_session_id" | "status">[];
}

interface CompletedTask {
  goalId: string;
  id: string;
  key: string;
}

export interface UsageData {
  goals?: readonly UsageGoal[];
  receipts?: readonly UsageReceipt[];
  messages?: readonly Message[];
  deliveries?: readonly Delivery[];
  summaries?: readonly RoomTokenUsageSummary[];
  rooms?: readonly Pick<Room, "id" | "worktree_id">[];
  /** Accepts both WorktreeRecord[] and listWorktrees() status views. */
  worktrees?: readonly (Tree | { record: Tree })[];
}

export type UsageDimension = "project" | "agent" | "day" | "model";
/** A missing filter selects all values. A null filter selects unknown values only. */
export type UsageQuery = Partial<Record<UsageDimension, string | null>> & {
  groupBy?: UsageDimension;
  /** Inclusive calendar dates in UTC, YYYY-MM-DD. */
  from?: string;
  to?: string;
};

interface Counts {
  tokens: number | null;
  quality: "measured" | "estimated" | "mixed" | "unknown";
}

export type UsageRow = Counts & Record<UsageDimension, string | null> & {
  cost?: UsageCost;
  requestedModel?: boolean;
  fromSummary?: boolean;
  tasks?: CompletedTask[];
  pullRequests?: PullRequest[];
};

function readUsage(usage?: TokenUsage | null): Counts {
  if (usage) {
    const parts = [usage.input_tokens, usage.output_tokens, usage.cache_read_tokens, usage.cache_write_tokens];
    const total = usage.total_tokens || parts.reduce((sum, count) => sum + count, 0);
    if (total > 0 && [usage.total_tokens, ...parts, total].every(n => Number.isSafeInteger(n) && n >= 0)) {
      return { tokens: total, quality: usage.estimated ? "estimated" : "measured" };
    }
  }
  return { tokens: null, quality: "unknown" };
}

function utcDay(timestamp: number): string | null {
  if (!Number.isSafeInteger(timestamp) || timestamp <= 0) return null;
  // Match api.ts dateFromTimestamp for legacy seconds.
  const ms = timestamp < 10_000_000_000 ? timestamp * 1000 : timestamp;
  return ms < Date.UTC(10000, 0, 1) ? new Date(ms).toISOString().slice(0, 10) : null;
}

function validDate(value: string) {
  if (!/^\d{4}-\d\d-\d\d$/.test(value)) return false;
  const date = new Date(value + "T00:00:00Z");
  return Number.isFinite(date.getTime()) && date.toISOString().startsWith(value);
}

function indexProjects(data: UsageData) {
  const roots = new Map<string, string | null>();
  const byId = new Map<string, string | null>();
  function add(map: typeof roots, id: string, root: string | null) {
    map.set(id, map.has(id) && map.get(id) !== root ? null : root);
  }
  for (const entry of data.worktrees ?? []) {
    const tree = "record" in entry ? entry.record : entry;
    if (!tree.repo_root.trim()) continue;
    add(byId, tree.id, tree.repo_root);
    if (tree.room_id) add(roots, tree.room_id, tree.repo_root);
  }
  for (const room of data.rooms ?? []) {
    if (room.worktree_id && byId.has(room.worktree_id)) {
      add(roots, room.id, byId.get(room.worktree_id) ?? null);
    }
  }
  return roots;
}

function pairKey(scope: string, id: string) {
  return JSON.stringify([scope, id]);
}

function validCost(cost?: UsageCost | null): cost is UsageCost {
  return !!cost && /^[A-Z]{3}$/.test(cost.currency) && Number.isSafeInteger(cost.micros)
    && cost.micros >= 0 && typeof cost.estimated === "boolean";
}

function bucketsBy<T, K>(items: readonly T[], keyOf: (item: T) => K) {
  const buckets = new Map<K, T[]>();
  for (const item of items) {
    const key = keyOf(item);
    const group = buckets.get(key) ?? [];
    group.push(item);
    buckets.set(key, group);
  }
  return buckets;
}

function indexReceipts(receipts: readonly UsageReceipt[]) {
  const owners = new Map<string, string | null>();
  const receiptKey = (r: UsageReceipt) => pairKey(r.room_id, r.receipt_id);
  for (const receipt of receipts) {
    const id = receiptKey(receipt);
    const previous = owners.get(id);
    owners.set(id, previous !== undefined && previous !== receipt.message_id ? null : receipt.message_id);
  }
  return bucketsBy(
    receipts.filter(r => r.receipt_id.trim() && owners.get(receiptKey(r)) !== null),
    r => pairKey(r.room_id, r.message_id),
  );
}

function charge(receipts: readonly UsageReceipt[]) {
  const costs = receipts.map(r => r.cost).filter(validCost);
  const measured = costs.filter(cost => !cost.estimated);
  const preferred = measured.length ? measured : costs;
  const first = preferred[0];
  return preferred.every(cost => cost.currency === first.currency && cost.micros === first.micros)
    ? first : undefined;
}

function resolveModel(receipts: readonly UsageReceipt[], deliveries: readonly Delivery[]) {
  const models = (records: readonly { model?: string | null }[]) =>
    new Set(records.map(record => record.model?.trim()).filter(Boolean));
  const reported = models(receipts);
  const candidates = reported.size ? reported : models(deliveries);
  const model = candidates.size === 1 ? [...candidates][0] ?? null : null;
  return { model, requestedModel: !!model && !reported.size };
}

function indexTasks(goals: readonly UsageGoal[]) {
  const completed = goals.flatMap(({ goal, tasks }) => tasks
    .filter(task => task.status === "done" && task.goal_id === goal.id && task.dispatch_message_id)
    .map(task => ({ room: goal.room_id, task })));
  return bucketsBy(completed, item => pairKey(item.room, item.task.dispatch_message_id!));
}

function resolveMessage(copies: Message[]) {
  if (copies.length === 1) return { message: copies[0], counts: readUsage(copies[0].token_usage) };
  const versions = copies.map(message => ({ message, counts: readUsage(message.token_usage) }));
  const measured = versions.filter(v => v.counts.quality === "measured");
  const preferred = measured.length ? measured : versions.filter(v => v.counts.quality === "estimated");
  const best = preferred[0] ?? versions[0];
  const consistent = preferred.every(v => v.counts.tokens === best.counts.tokens);
  return { message: best.message, counts: consistent ? best.counts : readUsage(null) };
}

function summaryRemainder(
  summary: RoomTokenUsageSummary,
  known: readonly UsageRow[],
  project: string | null,
) {
  // listRoomMessages can be paginated. Only the remaining usage is undated.
  const rows: UsageRow[] = [];
  const count = summary.message_count - known.length;
  const remaining = (readUsage(summary).tokens ?? 0) - known.reduce((sum, row) => sum + (row.tokens ?? 0), 0);
  if (remaining <= 0 || count <= 0) return rows;
  const estimates = summary.estimated_count - known.filter(row => row.quality === "estimated").length;
  const deductions = new Map<string | null, number>();
  for (const row of known) deductions.set(row.agent, (deductions.get(row.agent) ?? 0) + (row.tokens ?? 0));
  const peers = Object.entries(summary.by_peer).map(([agent, u]) => ({
    agent, tokens: (readUsage(u).tokens ?? 0) - (deductions.get(agent) ?? 0), estimated: u.estimated,
  }));
  const reconciled = peers.every(peer => peer.tokens >= 0)
    && peers.reduce((sum, peer) => sum + peer.tokens, 0) === remaining;
  const parts = reconciled ? peers : [{ agent: null, tokens: remaining, estimated: true }];
  for (const { agent, tokens, estimated } of parts) {
    if (!tokens) continue;
    // by_peer.estimated is an OR across messages, not a breakdown of token counts.
    const quality = estimates === 0 ? "measured"
      : estimates === count ? "estimated"
      : estimated === false ? "measured" : "mixed";
    rows.push({ project, agent, tokens, quality, day: null, model: null, fromSummary: true });
  }
  return rows;
}

/** Joins local metadata only. Message text, workspace defaults and current room models are not usage evidence. */
export function adaptUsage(data: UsageData): UsageRow[] {
  const messages = bucketsBy(data.messages ?? [], m => pairKey(m.room_id, m.id));
  const projects = indexProjects(data);
  const deliveries = bucketsBy(data.deliveries ?? [], d => pairKey(d.room_id, d.message_id));
  const receipts = indexReceipts(data.receipts ?? []);
  const completed = indexTasks(data.goals ?? []);
  const rows: UsageRow[] = [];
  const loaded = new Map<string, UsageRow[]>();
  for (const [key, copies] of messages) {
    const { message, counts } = resolveMessage(copies);
    const evidence = receipts.get(key) ?? [];
    const dispatch = message.reply_to && pairKey(message.room_id, message.reply_to);
    const tasks = dispatch ? (completed.get(dispatch) ?? [])
      .filter(({ task }) => task.assignee_peer === message.from_peer &&
        (!task.worker_session_id || task.worker_session_id === message.from_session))
      .map(({ task }) => ({ id: task.id, key: task.key, goalId: task.goal_id })) : [];
    const requests = dispatch
      ? (deliveries.get(dispatch) ?? []).filter(d =>
          d.status === "delivered" && d.target_peer === message.from_peer &&
          (!d.target_session || !message.from_session || d.target_session === message.from_session))
      : [];
    const project = projects.get(message.room_id) ?? null;
    const row = {
      ...counts,
      project,
      pullRequests: evidence.flatMap(r => r.pullRequests ?? []).filter(pr =>
        pr.repo_root === project && Number.isSafeInteger(pr.number) && pr.number > 0 &&
        pr.merged_at !== null && utcDay(pr.merged_at) !== null),
      agent: message.from_peer || null,
      day: utcDay(message.created_at),
      ...resolveModel(evidence, requests),
      cost: charge(evidence),
      tasks,
    };
    rows.push(row);
    if (row.tokens !== null) {
      const room = loaded.get(message.room_id) ?? [];
      room.push(row);
      loaded.set(message.room_id, room);
    }
  }
  const snapshots = new Map(data.summaries?.map(summary => [summary.room_id, summary]));
  for (const [roomId, summary] of snapshots) {
    const project = projects.get(roomId) ?? null;
    for (const row of summaryRemainder(summary, loaded.get(roomId) ?? [], project)) rows.push(row);
  }
  return rows;
}

interface CurrencyTotal {
  currency: string;
  measured: bigint | null;
  estimated: bigint | null;
}

function aggregate(rows: readonly UsageRow[]) {
  const result = {
    tokens: null as number | null, measured: 0, estimated: 0, mixed: 0,
    unknown: 0, unpriced: 0, requestedModel: 0, fromSummary: false,
  };
  const costs = new Map<string, CurrencyTotal>();
  const tasks = new Map<string, CompletedTask>();
  const pullRequests = new Map<string, PullRequest>();
  for (const row of rows) {
    for (const pr of row.pullRequests ?? []) pullRequests.set(pairKey(pr.repo_root, String(pr.number)), pr);
    for (const task of row.tasks ?? []) tasks.set(pairKey(task.goalId, task.id), task);
    if (row.requestedModel) result.requestedModel++;
    if (row.fromSummary) result.fromSummary = true;
    if (row.cost) {
      const { currency, estimated, micros } = row.cost;
      const amount = costs.get(currency) ?? { currency, measured: null, estimated: null };
      const kind = estimated ? "estimated" : "measured";
      amount[kind] = (amount[kind] ?? BigInt(0)) + BigInt(micros);
      costs.set(currency, amount);
    } else {
      result.unpriced++;
    }
    if (row.quality === "unknown" || row.tokens === null) {
      result.unknown++;
    } else {
      result.tokens = (result.tokens ?? 0) + row.tokens;
      result[row.quality] += row.tokens;
    }
  }
  return {
    ...result,
    tasks: [...tasks.values()],
    pullRequests: [...pullRequests.values()],
    costs: [...costs.values()].sort((a, b) => a.currency.localeCompare(b.currency)),
  };
}

export function summarizeUsage(rows: readonly UsageRow[], query: UsageQuery = {}) {
  const { from, to } = query;
  const invalidRange = Boolean((from && !validDate(from)) || (to && !validDate(to)) || (from && to && from > to));
  const filtered = rows.filter(row =>
    !invalidRange &&
    (!from || (row.day !== null && row.day >= from)) &&
    (!to || (row.day !== null && row.day <= to)) &&
    (query.day === undefined || row.day === query.day) &&
    (query.model === undefined || row.model === query.model) &&
    (query.project === undefined || row.project === query.project) &&
    (query.agent === undefined || row.agent === query.agent)
  );
  const buckets = bucketsBy(filtered, row => row[query.groupBy ?? "project"]);
  const groups = Array.from(buckets, ([key, group]) => ({ key, ...aggregate(group) }));
  return { total: aggregate(filtered), groups, invalidRange };
}
