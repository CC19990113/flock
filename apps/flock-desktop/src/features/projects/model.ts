import { assignAgents, type ProjectAgent, type ProjectPeer } from "./agents";
import { buildGoalDag, dagBlockers, dagStatus, type DagBlockReason, type DagStatus } from "../../goalDag";
import type { Goal, GoalTask, GoalDetail, Room, SessionRef, WorktreeStatusView } from "../../types";

export interface ProjectSources {
  worktrees: readonly WorktreeStatusView[];
  rooms?: readonly Room[];
  goals?: readonly GoalDetail[];
  peers?: readonly ProjectPeer[];
  sessions?: readonly SessionRef[];
}

type Tree = WorktreeStatusView | null;

export interface Project {
  repoRoot: string;
  name: string;
  worktrees: WorktreeStatusView[];
  rooms: { room: Room; worktree: Tree }[];
  goals: { goal: Goal; worktree: Tree }[];
  agents: ProjectAgent[];
  tasks: ProjectTask[];
  pullRequests: { url: string; tasks: ProjectTask[] }[];
}

export interface ProjectTask {
  goal: Goal;
  task: GoalTask;
  worktree: Tree;
  status: DagStatus;
  blocker: { reason: DagBlockReason; keys: string[] } | null;
}

export function needsAttention({ blocker, status }: ProjectTask) {
  return Boolean(blocker) || status === "failed" || status === "needs_input" || status === "needs_review";
}

export function progress(tasks: readonly ProjectTask[]) {
  const done = tasks.filter(t => t.status === "done").length;
  const blocked = tasks.filter(t => t.blocker || t.status === "needs_input" || t.status === "needs_review").length;
  return { done, total: tasks.length, blocked };
}

// The Hub has no PR status field. Keep attribution and discard fragments and query strings.
function referencedPullRequests(tasks: ProjectTask[]) {
  const links = new Map<string, Set<ProjectTask>>();
  const pattern = /(?:^|[\s(<\["'：])(https:\/\/github\.com\/[\w-]+\/[\w.-]+\/pull\/[1-9]\d*)(?=$|[\s?#)>\]"'，。]|[.,;](?:\s|$))/gi;
  for (const row of tasks) {
    for (const [, url] of (row.task.summary ?? "").matchAll(pattern)) {
      const sources = links.get(url) ?? new Set<ProjectTask>();
      sources.add(row);
      links.set(url, sources);
    }
  }
  return Array.from(links, ([url, sources]) => ({ url, tasks: Array.from(sources) }));
}

interface Location {
  project: Project;
  worktree: Tree;
}

// Hub paths can be from a different OS. Preserve case, drive roots and UNC prefixes.
export function pathKey(path?: string | null) {
  if (typeof path !== "string" || !path.trim()) return "";
  const value = /^(?:[a-z]:[\\/]|\\\\)/i.test(path) ? path.replace(/\\/g, "/") : path;
  if (/^([a-z]:)?\/+$/i.test(value)) return value.replace(/\/+$/, "/");
  return value.replace(/\/+$/, "");
}

export type ProjectHit =
  | { kind: "task"; text: string; goalId: string; id: string }
  | { kind: "goal" | "room" | "worktree" | "agent"; text: string; id: string };

// The card already shows the repository. Only add shortcuts for matches hidden inside it.
export function projectHits(project: Project, search: string): ProjectHit[] | null {
  const query = search.trim().toLowerCase();
  if (!query) return [];
  const matches = (value?: string | null) => typeof value === "string" && value.toLowerCase().includes(query);
  const rootMatch = matches(project.repoRoot) || project.worktrees.some(w => matches(w.record.repo_root));
  const hits: ProjectHit[] = [];
  for (const { task, goal } of project.tasks) {
    if (matches(task.key) || matches(task.title)) hits.push({
      kind: "task", text: task.title && task.title !== task.key ? task.key + " · " + task.title : task.key, id: task.id, goalId: goal.id,
    });
  }
  for (const { goal } of project.goals) {
    if (matches(goal.title)) hits.push({ kind: "goal", text: goal.title, id: goal.id });
  }
  for (const { room } of project.rooms) {
    if (matches(room.title)) hits.push({ kind: "room", text: room.title || room.id, id: room.id });
  }
  for (const { record, current_branch } of project.worktrees) {
    const text = [current_branch, record.branch, record.name, rootMatch ? undefined : record.path].find(matches);
    if (text) hits.push({ kind: "worktree", text, id: record.id });
  }
  for (const agent of project.agents) {
    const text = [agent.name, agent.peerId].find(matches);
    if (text) hits.push({ kind: "agent", text, id: agent.peerId });
  }
  return rootMatch || hits.length ? hits : null;
}

// A shared identifier is not enough to select a tree if two records claim it.
function index() {
  const entries = new Map<string, Location | null>();
  return {
    add(key: string | undefined | null, value: Location) {
      if (!key) return;
      const old = entries.get(key);
      entries.set(key, old === undefined || old === value ? value : null);
    },
    get: (key?: string | null) => key ? entries.get(key) : undefined,
  };
}

export function hasProjectIdentity({ record }: WorktreeStatusView) {
  return !!pathKey(record.repo_root) && !!record.id.trim();
}

export function buildProjects({ worktrees, rooms = [], goals = [], peers = [], sessions = [] }: ProjectSources): Project[] {
  const groups = new Map<string, Map<string, WorktreeStatusView>>();
  for (const view of worktrees) {
    if (!hasProjectIdentity(view)) continue;
    const root = pathKey(view.record.repo_root);
    const group = groups.get(root) ?? new Map<string, WorktreeStatusView>();
    group.set(view.record.id, view);
    groups.set(root, group);
  }
  const projects: Project[] = [];
  const treeId = index(), treePath = index(), treeRoom = index(), treeGoal = index();
  const roots = new Map<string, Location>();
  for (const [repoRoot, trees] of groups) {
    const project: Project = {
      repoRoot, name: repoRoot.split("/").pop() || repoRoot,
      worktrees: Array.from(trees.values()), rooms: [], goals: [], agents: [], tasks: [], pullRequests: [],
    };
    projects.push(project);
    roots.set(repoRoot, { project, worktree: null });
    for (const worktree of trees.values()) {
      const { record } = worktree;
      const location = { project, worktree };
      treeId.add(record.id, location);
      treePath.add(pathKey(record.path), location);
      treeRoom.add(record.room_id, location);
      treeGoal.add(record.goal_id, location);
    }
  }
  function byPath(path?: string | null) {
    const key = pathKey(path);
    return treePath.get(key) ?? roots.get(key);
  }

  // Resolve either direction independently. Goal or room snapshots may be partial.
  const goalRoom = index(), goalId = index();
  for (const { goal } of goals) {
    const place = treeGoal.get(goal.id) ?? treeRoom.get(goal.room_id)
      ?? byPath(goal.canonical_workspace) ?? byPath(goal.workspace_path);
    if (!place) continue;
    goalRoom.add(goal.room_id, place);
    goalId.add(goal.id, place);
  }
  const roomId = index(), roomGoal = index();
  for (const room of rooms) {
    const place = room.worktree_id ? treeId.get(room.worktree_id)
      : treeRoom.get(room.id) ?? treeGoal.get(room.goal_id) ?? byPath(room.default_cwd)
        ?? goalId.get(room.goal_id) ?? goalRoom.get(room.id);
    if (!place) continue;
    roomId.add(room.id, place);
    roomGoal.add(room.goal_id, place);
    place.project.rooms.push({ room, worktree: place.worktree });
  }

  for (const { goal, tasks } of goals) {
    const home = treeGoal.get(goal.id) ?? roomId.get(goal.room_id) ?? roomGoal.get(goal.id) ?? goalId.get(goal.id);
    if (home) home.project.goals.push({ goal, worktree: home.worktree });
    if (!home && !tasks.some(task => byPath(task.workspace_path))) continue;
    const dag = buildGoalDag(tasks.filter(task => task.goal_id === goal.id));
    const blockers = dagBlockers(dag);
    for (const [i, node] of dag.nodes.entries()) {
      const { task } = node;
      // Unregistered explicit paths retain the goal context but never inherit its branch.
      const place = task.workspace_path
        ? byPath(task.workspace_path) ?? (home && roots.get(home.project.repoRoot)) : home;
      if (!place) continue;
      const blocker = blockers[i];
      place.project.tasks.push({
        goal, task, worktree: place.worktree, status: dagStatus(node, dag.nodes, goal.status),
        blocker: blocker && {
          reason: blocker.reason,
          keys: blocker.lockHolder ? [blocker.lockHolder] : blocker.reason === "invalid"
            ? node.unresolved : blocker.nodes.map(n => dag.nodes[n].key),
        },
      });
    }
  }
  assignAgents(projects, peers, sessions, byPath);
  for (const project of projects) project.pullRequests = referencedPullRequests(project.tasks);
  return projects.sort((a, b) => a.repoRoot.localeCompare(b.repoRoot));
}
