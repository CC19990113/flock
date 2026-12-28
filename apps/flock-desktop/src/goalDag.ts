import type { GoalDetail, GoalTask } from "./types";

export const NODE_WIDTH = 172;
export const NODE_HEIGHT = 84;
const COLUMN_GAP = 54;
const ROW_GAP = 18;
const PAD = 16;

export type DagIssue = "invalid" | "duplicateKey" | "duplicateDependency" | "unresolved" | "cycle";

export interface DagNode {
  task: GoalTask;
  id: string;
  key: string;
  parents: number[];
  children: number[];
  issues: Set<DagIssue>;
  unresolved: string[];
  rank: number;
  x: number;
  y: number;
}

export interface DagEdge {
  from: number;
  to: number;
  path: string;
}

export interface GoalDag {
  nodes: DagNode[]; // Input order for the existing task cards
  order: number[]; // Left to right, top to bottom for keyboard navigation
  edges: DagEdge[];
  width: number;
  height: number;
}

export type DagBlockReason = "invalid" | "failed" | "cancelled" | "dependency" | "locked";

export interface DagBlocker {
  reason: DagBlockReason;
  nodes: number[];
  lockHolder?: string;
}

function clean(value: unknown) {
  return typeof value === "string" ? value.trim() : "";
}

function makeNodes(tasks: readonly GoalTask[]): DagNode[] {
  const keys = new Map<string, number>();
  const ids = new Set<string>();
  const nodes = tasks.map((task, i): DagNode => {
    const key = clean(task?.key);
    const issues = new Set<DagIssue>();
    let id = JSON.stringify([clean(task?.id), key]);
    if (ids.has(id)) id += `#${i}`;
    ids.add(id);
    if (!key || !Array.isArray(task.blocked_by)) issues.add("invalid");
    if (key) keys.set(key, keys.has(key) ? -1 : i);
    return {
      task: { ...task, assignee_peer: clean(task?.assignee_peer) },
      id, key: key || `#${i + 1}`, issues, unresolved: [],
      parents: [], children: [], rank: 0, x: 0, y: 0,
    };
  });

  nodes.forEach((node, i) => {
    const { task, issues } = node;
    if (keys.get(clean(task.key)) === -1) issues.add("duplicateKey");
    const seen = new Set<string>();
    for (const raw of Array.isArray(task.blocked_by) ? task.blocked_by : []) {
      if (typeof raw !== "string") issues.add("invalid");
      const key = clean(raw);
      if (!key) continue;
      if (seen.has(key)) {
        issues.add("duplicateDependency");
        continue;
      }
      seen.add(key);
      const parent = keys.get(key);
      if (parent === undefined || parent === -1) {
        issues.add("unresolved");
        node.unresolved.push(key);
      } else {
        node.parents.push(parent);
        nodes[parent].children.push(i);
      }
    }
    // Keep the card's dependency text consistent with the graph, including missing keys.
    task.key = node.key;
    task.title = clean(task.title);
    task.blocked_by = [...seen];
  });
  return nodes;
}

function compareKey(a: DagNode, b: DagNode) {
  if (a.key !== b.key) return a.key < b.key ? -1 : 1;
  return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
}

// Iterative Kosaraju traversal. Rank the strongly connected components in
// topological order so even a corrupt cycle retains its incoming/outgoing paths.
function rankNodes(nodes: DagNode[]) {
  const visited = new Set<number>();
  const finished: number[] = [];
  for (let i = 0; i < nodes.length; i++) {
    if (visited.has(i)) continue;
    visited.add(i);
    const stack = [{ index: i, next: 0 }];
    while (stack.length) {
      const frame = stack[stack.length - 1];
      const child = nodes[frame.index].children[frame.next++];
      if (child === undefined) {
        finished.push(frame.index);
        stack.pop();
      } else if (!visited.has(child)) {
        visited.add(child);
        stack.push({ index: child, next: 0 });
      }
    }
  }

  const assigned = new Set<number>();
  for (const start of finished.reverse()) {
    if (assigned.has(start)) continue;
    const component = new Set([start]);
    let rank = 0;
    for (const i of component) {
      for (const parent of nodes[i].parents) {
        if (assigned.has(parent)) rank = Math.max(rank, nodes[parent].rank + 1);
        else component.add(parent);
      }
    }
    for (const i of component) {
      assigned.add(i);
      const node = nodes[i];
      node.rank = rank;
      if (component.size > 1 || node.parents.includes(i)) {
        node.issues.add("cycle");
        node.parents = node.parents.filter((p) => !component.has(p));
        node.children = node.children.filter((c) => !component.has(c));
      }
    }
  }
}

function orderedColumns(nodes: DagNode[]) {
  const columns: number[][] = [];
  nodes.forEach((node, i) => (columns[node.rank] ??= []).push(i));
  for (const column of columns) column.sort((a, b) => compareKey(nodes[a], nodes[b]));

  // Barycentric sweeps keep parallel branches together. Status, locale and
  // arrival order never participate in the layout.
  const positions = new Map<number, number>();
  function sweep(layers: number[][], direction: "parents" | "children") {
    for (const column of layers) {
      const weights = new Map<number, number>();
      for (const i of column) {
        const adjacent = nodes[i][direction];
        const sum = adjacent.reduce((s, n) => s + positions.get(n)!, 0);
        weights.set(i, adjacent.length ? sum / adjacent.length : positions.get(i) ?? 0);
      }
      column.sort((a, b) => weights.get(a)! - weights.get(b)!);
      column.forEach((i, row) => positions.set(i, row - (column.length - 1) / 2));
    }
  }
  sweep(columns, "parents");
  sweep([...columns].reverse(), "children");
  return columns;
}

// Spread fan-in and fan-out across the side of a task. The last segment
// always points right, so arrowheads stay clear of the destination.
function port(node: DagNode, neighbors: number[], index: number) {
  const offset = index - (neighbors.length - 1) / 2;
  return node.y + NODE_HEIGHT / 2 + offset * Math.min(18, 48 / Math.max(1, neighbors.length - 1));
}

function edgePath(nodes: DagNode[], from: number, to: number, top: number, outPort: number, inPort: number) {
  const a = nodes[from];
  const b = nodes[to];
  const x = a.x + NODE_WIDTH;
  const y = port(a, a.children, outPort);
  const endX = b.x - 4;
  const endY = port(b, b.parents, inPort);
  const start = `M${x} ${y}`;
  if (b.rank === a.rank + 1) {
    return `${start} C${x + 28} ${y} ${endX - 28} ${endY} ${endX - 7} ${endY} H${endX}`;
  }
  // Long edges leave/enter only in the column gaps, bypassing every card.
  return `${start} C${x + 36} ${y} ${x + 14} ${top} ${x + 44} ${top}` +
    ` H${endX - 44} C${endX - 14} ${top} ${endX - 36} ${endY} ${endX - 7} ${endY} H${endX}`;
}

export function resolveGoalDetail(
  goals: readonly GoalDetail[],
  filteredGoals: readonly GoalDetail[],
  selectedGoalId: string,
) {
  // A notification can select a goal before its snapshot arrives.
  if (selectedGoalId) return goals.find((d) => d.goal.id === selectedGoalId) ?? null;
  return filteredGoals[0] ?? goals[0] ?? null;
}

export function buildGoalDag(tasks: readonly GoalTask[]): GoalDag {
  const nodes = makeNodes(tasks);
  if (!nodes.length) return { nodes, order: [], edges: [], width: 0, height: 0 };
  rankNodes(nodes);
  const columns = orderedColumns(nodes);
  const order = columns.flat();
  const rows = columns.reduce((max, column) => Math.max(max, column.length), 0);
  for (const column of columns) {
    column.forEach((i, row) => {
      nodes[i].x = PAD + nodes[i].rank * (NODE_WIDTH + COLUMN_GAP);
      nodes[i].y = (row + (rows - column.length) / 2) * (NODE_HEIGHT + ROW_GAP);
    });
  }

  // Route shortcuts from the upper ports. Reuse a horizontal lane only
  // after its previous edge has reached the destination column.
  for (const node of nodes) {
    node.parents.sort((a, b) => nodes[a].rank - nodes[b].rank || nodes[a].y - nodes[b].y);
    node.children.sort((a, b) => nodes[b].rank - nodes[a].rank || nodes[a].y - nodes[b].y);
  }
  const inputs = nodes.map(node => new Map(node.parents.map((parent, i) => [parent, i])));
  const released: number[][] = [];
  const free: number[] = [];
  let laneCount = 0;
  const links: { from: number; to: number; lane: number; outPort: number }[] = [];
  // Each long edge takes a free lane and returns it at its destination.
  columns.forEach((column, start) => {
    for (const lane of released[start] ?? []) free.push(lane);
    for (const from of column) {
      nodes[from].children.forEach((to, outPort) => {
        const end = nodes[to].rank;
        let lane = 0;
        if (end > start + 1) {
          lane = free.pop() ?? laneCount++;
          (released[end] ??= []).push(lane);
        }
        links.push({ from, to, lane, outPort });
      });
    }
  });
  // Keep tasks visible on opening even for an almost fully connected DAG.
  const spacing = Math.min(10, 120 / Math.max(1, laneCount));
  const top = PAD + (laneCount ? laneCount * spacing + 8 : 0);
  for (const node of nodes) node.y += top;
  const edges = links.map(({ from, to, lane, outPort }) => ({
    from, to, path: edgePath(nodes, from, to, PAD + lane * spacing, outPort, inputs[to].get(from)!),
  }));
  return {
    nodes, order, edges,
    width: PAD * 2 + columns.length * (NODE_WIDTH + COLUMN_GAP) - COLUMN_GAP,
    height: top + rows * (NODE_HEIGHT + ROW_GAP) - ROW_GAP + PAD,
  };
}

// Search and status navigation follow the same order as the keyboard, even
// when a refreshed snapshot arrives in a different order.
export function findDagMatches({ nodes, order }: GoalDag, query: string) {
  const needle = query.trim().toLowerCase();
  if (!needle) return [];
  return order.filter((i) => {
    const { key, task } = nodes[i];
    return [key, task.title, task.assignee_peer].some((field) => field.toLowerCase().includes(needle));
  });
}

export function nextDagNode(nodes: DagNode[], candidates: number[], selectedId: string | null) {
  if (!candidates.length) return null;
  const current = candidates.findIndex((i) => nodes[i].id === selectedId);
  return nodes[candidates[(current + 1) % candidates.length]];
}

function invalidDependencies(node: DagNode) {
  return node.issues.has("cycle") || node.issues.has("invalid") ||
    node.issues.has("duplicateKey") || node.unresolved.length > 0;
}

// Reuse upstream failures in topological order. Completed branches no longer
// constrain their descendants. Keep traceDag independent for full path highlighting.
export function dagBlockers({ nodes, order }: GoalDag) {
  const causes: Set<number>[] = [];
  const result: (DagBlocker | null)[] = [];
  for (const i of order) {
    const node = nodes[i];
    const upstream = new Set<number>();
    causes[i] = upstream;
    if (node.task.status !== "done") {
      for (const parent of node.parents) {
        for (const cause of causes[parent]) upstream.add(cause);
      }
    }
    result[i] = dagBlocker(i, nodes, upstream);
    if (node.task.status === "failed" || node.task.status === "cancelled") upstream.add(i);
  }
  return result;
}

export function dagBlocker(index: number, nodes: DagNode[], causes?: Set<number>): DagBlocker | null {
  const node = nodes[index];
  if (!node || node.task.status !== "pending") return null;
  if (invalidDependencies(node)) {
    return { reason: "invalid", nodes: [] };
  }

  const blockers = node.parents.filter((parent) => nodes[parent].task.status !== "done");
  if (blockers.length) {
    const pending = causes ?? new Set(blockers);
    if (!causes) {
      for (const i of pending) {
        for (const parent of nodes[i].parents) {
          if (nodes[parent].task.status !== "done") pending.add(parent);
        }
      }
    }
    const upstream = [...pending];
    const failed = upstream.filter((i) => nodes[i].task.status === "failed");
    if (failed.length) return { reason: "failed", nodes: failed };
    const cancelled = upstream.filter((i) => nodes[i].task.status === "cancelled");
    if (cancelled.length) return { reason: "cancelled", nodes: cancelled };
    return { reason: "dependency", nodes: blockers };
  }

  if (node.task.blocked_by_lock_holder) {
    return { reason: "locked", nodes: [], lockHolder: node.task.blocked_by_lock_holder };
  }
  return null;
}

export function dagStatus(node: DagNode, nodes: DagNode[], goalStatus?: string) {
  switch (node.task.status) {
    case "pending": break;
    case "done": case "running": case "needs_review": case "needs_input": case "failed": case "cancelled":
      return node.task.status;
    default: return "unknown";
  }
  // Only the explanation needs a transitive walk. The scheduler checks
  // immediate parents, so counts and cards can use that cheaper predicate.
  if (invalidDependencies(node) || node.parents.some((i) => nodes[i].task.status !== "done")) return "blocked";
  if (node.task.blocked_by_lock_holder) return "locked";
  if (goalStatus === "paused") return "paused";
  if (goalStatus === "pending_approval") return "approval";
  if (goalStatus !== undefined && goalStatus !== "active" && goalStatus !== "needs_attention") return "unknown";
  return "pending";
}

export type DagStatus = ReturnType<typeof dagStatus>;

export function summarizeDag({ nodes, order }: GoalDag, goalStatus?: string) {
  // Use the same classification for counts, navigation and both node views.
  const statuses = nodes.map((node) => dagStatus(node, nodes, goalStatus));
  const groups: Record<DagStatus, number[]> = {
    failed: [], needs_input: [], needs_review: [], running: [], pending: [],
    blocked: [], locked: [], paused: [], approval: [], done: [], cancelled: [], unknown: [],
  };
  for (const i of order) groups[statuses[i]].push(i);
  const visible = (Object.keys(groups) as DagStatus[]).filter((status) => groups[status].length);
  return { statuses, groups, visible };
}

type ScrollMetrics = Pick<HTMLElement,
  "scrollLeft" | "scrollTop" | "clientWidth" | "clientHeight" | "scrollWidth" | "scrollHeight"
>;

// Fractions of the scrollable content. A centered, fully visible axis always
// spans the map, even when the canvas is smaller than the scroll container.
export function dagViewport(el: ScrollMetrics) {
  const { scrollWidth, scrollHeight, clientWidth, clientHeight } = el;
  if (![clientWidth, clientHeight, scrollWidth, scrollHeight].every(n => Number.isFinite(n) && n > 0) ||
      !Number.isFinite(el.scrollLeft) || !Number.isFinite(el.scrollTop) ||
      (scrollWidth <= clientWidth && scrollHeight <= clientHeight)) {
    return null;
  }
  const width = Math.min(1, clientWidth / scrollWidth);
  const height = Math.min(1, clientHeight / scrollHeight);
  return {
    x: Math.max(0, Math.min(1 - width, el.scrollLeft / scrollWidth)),
    y: Math.max(0, Math.min(1 - height, el.scrollTop / scrollHeight)),
    width, height,
  };
}

// Keep the same graph coordinate under the center when resizing or zooming.
// A larger viewport can temporarily clamp that coordinate to an edge.
export function dagCenter(offset: number, size: number, extent: number, scale: number, previous: number) {
  if (!Number.isFinite(scale) || scale <= 0) return previous;
  const projected = Math.max(0, Math.min(extent * scale - size, previous * scale - size / 2));
  return Math.abs(projected - offset) <= 1 ? previous : (offset + size / 2) / scale;
}

function reachable(nodes: DagNode[], index: number, direction: "parents" | "children") {
  const result = new Set(nodes[index][direction]);
  for (const i of result) {
    for (const next of nodes[i][direction]) result.add(next);
  }
  return result;
}

export function traceDag(nodes: DagNode[], index: number) {
  return { upstream: reachable(nodes, index, "parents"), downstream: reachable(nodes, index, "children") };
}
