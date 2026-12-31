import type { PeerStatusSummary, SessionRef, WorktreeStatusView } from "../../types";
import type { Project } from "./model";

export type ProjectPeer = Pick<PeerStatusSummary, "id" | "display_name" | "online">;
type Tree = WorktreeStatusView | null;

export interface ProjectSession {
  sessionId: string;
  session: SessionRef | null;
  worktrees: WorktreeStatusView[];
}

export interface ProjectAgent {
  peerId: string;
  name: string;
  online?: boolean;
  worktrees: WorktreeStatusView[];
  sessions: ProjectSession[];
}

const pair = (peerId: string, sessionId: string) => JSON.stringify([peerId, sessionId]);

export function assignAgents(
  projects: Project[],
  peers: readonly ProjectPeer[],
  sessions: readonly SessionRef[],
  byPath: (path?: string | null) => { project: Project; worktree: Tree } | undefined,
) {
  const profiles = new Map(peers.map(p => [p.id, p]));
  const byPair = new Map<string, SessionRef>();
  const unique = new Map<string, SessionRef | null>();
  for (const session of sessions) {
    const key = pair(session.peer_id, session.session_id);
    const previous = byPair.get(key);
    if (previous && previous.updated_at >= session.updated_at) continue;
    byPair.set(key, session);
    const old = unique.get(session.session_id);
    unique.set(session.session_id, old === undefined || old?.peer_id === session.peer_id ? session : null);
  }

  const agents = new Map<Project, Map<string, ProjectAgent>>();
  function bind(project: Project, tree: Tree, peerId: string, sessionId?: string | null) {
    if (!peerId) return;
    const members = agents.get(project)!;
    let agent = members.get(peerId);
    if (!agent) {
      const peer = profiles.get(peerId);
      agent = { peerId, name: peer?.display_name || peerId, online: peer?.online, worktrees: [], sessions: [] };
      members.set(peerId, agent);
      project.agents.push(agent);
    }
    if (tree && !agent.worktrees.includes(tree)) agent.worktrees.push(tree);
    if (!sessionId) return;
    let row = agent.sessions.find(s => s.sessionId === sessionId);
    if (!row) {
      row = { sessionId, session: byPair.get(pair(peerId, sessionId)) ?? null, worktrees: [] };
      agent.sessions.push(row);
    }
    if (tree && !row.worktrees.includes(tree)) row.worktrees.push(tree);
  }

  for (const project of projects) {
    agents.set(project, new Map());
    for (const { room, worktree } of project.rooms) {
      for (const member of room.members ?? []) bind(project, worktree, member);
      for (const [peer, id] of Object.entries(room.peer_sessions ?? {})) bind(project, worktree, peer, id);
    }
    for (const { goal, worktree } of project.goals) {
      bind(project, worktree, goal.origin_peer, goal.origin_session);
    }
    for (const { task, worktree } of project.tasks) {
      bind(project, worktree, task.assignee_peer, task.worker_session_id);
    }
    for (const tree of project.worktrees) {
      const ref = tree.record.session_id && unique.get(tree.record.session_id);
      if (ref) bind(project, tree, ref.peer_id, ref.session_id);
    }
  }
  for (const session of byPair.values()) {
    const place = byPath(session.workspace_path);
    if (place) bind(place.project, place.worktree, session.peer_id, session.session_id);
  }
}

export const FRESH_MS = 5 * 60_000;

export function updatedAt(session: SessionRef) {
  const time = session.updated_at;
  return time < 10_000_000_000 ? time * 1000 : time;
}

export function sessionState(session: SessionRef | null, online: boolean | undefined, now: number, stale = false) {
  if (stale) return "stale";
  if (online === false || session?.run_state === "offline") return "offline";
  if (!session) return "unknown";
  const time = updatedAt(session);
  if (!Number.isFinite(time) || time <= 0 || time > now + FRESH_MS) return "unknown";
  if (now - time > FRESH_MS) return "stale";
  if (session.stalled) return "stalled";
  return session.run_state === "busy" ? "active" : session.run_state;
}
