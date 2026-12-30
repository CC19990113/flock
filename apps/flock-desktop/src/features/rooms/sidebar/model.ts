import type {
  ApprovalBlockedPayload,
  DeliveryRecord,
  DeliveryStatus,
  PeerStatusSummary,
  Room,
  RoomApproval,
  SessionRef,
} from "../../../types";

/** Structural subset of `RoomApproval` so tests can pass minimal fixtures. */
export type RoomApprovalLike = Pick<RoomApproval, "id" | "room_id" | "status"> &
  Partial<Pick<RoomApproval, "peer_id" | "title">>;

/**
 * Four-color status dot priority:
 *   1. approval (blue)  - pending approval
 *   2. error    (red)   - failed delivery
 *   3. running  (amber) - busy / active delivery / live stream
 *   4. idle     (green) - ready / finished
 */
export type RoomStatusTone = "approval" | "error" | "running" | "idle";

export interface RoomStatusInfo {
  tone: RoomStatusTone;
  pendingApprovalCount: number;
  failedDeliveryCount: number;
  activeDeliveryCount: number;
  hasLiveStream: boolean;
}

const ACTIVE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

const NON_AGENT_IDS = new Set([
  "human",
  "user",
  "system",
  "flock-goal",
  "goal-system",
]);

export const GENERAL_WORKSPACE_KEY = "";
export const PINNED_STORAGE_KEY = "flock.rooms.pinned.v1";
export const COLLAPSED_GROUPS_STORAGE_KEY = "flock.rooms.collapsedWorkspaces.v1";
export const ARCHIVED_GROUP_KEY = "__archived__";
export const PINNED_GROUP_KEY = "__pinned__";

export function normalizeWorkspacePath(raw?: string | null): string {
  const trimmed = (raw ?? "").trim();
  if (!trimmed) return GENERAL_WORKSPACE_KEY;
  // Strip trailing slashes except for filesystem root ("/" or "C:\").
  if (trimmed === "/" || /^[a-zA-Z]:[\\/]?$/.test(trimmed)) {
    return trimmed;
  }
  return trimmed.replace(/[\\/]+$/, "");
}

export function workspaceGroupKey(raw?: string | null): string {
  const normalized = normalizeWorkspacePath(raw);
  if (!normalized) return GENERAL_WORKSPACE_KEY;
  if (/^[a-zA-Z]:(?:[\\/]|$)/.test(normalized)) {
    const slash = normalized.replace(/\\/g, "/");
    if (/^[a-zA-Z]:\/?$/.test(slash)) {
      return `${slash[0].toLowerCase()}:/`;
    }
    return slash.replace(/\/+$/, "").toLowerCase();
  }
  return normalized;
}

export function extractWorkspaceKey(room: Pick<Room, "default_cwd">): string {
  return workspaceGroupKey(room.default_cwd);
}

export function extractWorkspaceLabel(
  normalizedCwd: string,
  generalLabel: string,
): string {
  if (!normalizedCwd) return generalLabel;
  if (normalizedCwd === "/" || /^[a-zA-Z]:[\\/]?$/.test(normalizedCwd)) {
    return normalizedCwd;
  }
  const parts = normalizedCwd.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || normalizedCwd;
}

export function deriveRoomStatusIndex(params: {
  rooms: readonly Room[];
  pendingApprovals?: readonly RoomApprovalLike[];
  approvalAlerts?: readonly ApprovalBlockedPayload[];
  deliveries?: readonly DeliveryRecord[];
  sessions?: readonly SessionRef[];
  activeStreamRoomIds?: ReadonlySet<string> | readonly string[];
}): Map<string, RoomStatusInfo> {
  const {
    rooms,
    pendingApprovals = [],
    approvalAlerts = [],
    deliveries = [],
    sessions = [],
    activeStreamRoomIds,
  } = params;

  const streamSet =
    activeStreamRoomIds instanceof Set
      ? activeStreamRoomIds
      : new Set(activeStreamRoomIds ?? []);

  const approvalCounts = new Map<string, number>();
  for (const approval of pendingApprovals) {
    if (approval.status === "pending" && approval.room_id) {
      approvalCounts.set(
        approval.room_id,
        (approvalCounts.get(approval.room_id) ?? 0) + 1,
      );
    }
  }
  for (const alert of approvalAlerts) {
    if (alert.room_id) {
      approvalCounts.set(
        alert.room_id,
        (approvalCounts.get(alert.room_id) ?? 0) + 1,
      );
    }
  }

  const failedCounts = new Map<string, number>();
  const activeCounts = new Map<string, number>();
  for (const delivery of deliveries) {
    if (!delivery.room_id) continue;
    if (delivery.status === "failed") {
      failedCounts.set(
        delivery.room_id,
        (failedCounts.get(delivery.room_id) ?? 0) + 1,
      );
    } else if (ACTIVE_DELIVERY_STATUSES.has(delivery.status)) {
      activeCounts.set(
        delivery.room_id,
        (activeCounts.get(delivery.room_id) ?? 0) + 1,
      );
    }
  }

  const busySessionIds = new Set<string>();
  const waitingApprovalSessionIds = new Set<string>();
  for (const session of sessions) {
    if (session.run_state === "waiting_approval") {
      waitingApprovalSessionIds.add(session.session_id);
    } else if (session.run_state === "busy") {
      busySessionIds.add(session.session_id);
    }
  }

  const result = new Map<string, RoomStatusInfo>();
  for (const room of rooms) {
    const pendingApprovalCount = approvalCounts.get(room.id) ?? 0;
    const failedDeliveryCount = failedCounts.get(room.id) ?? 0;
    const activeDeliveryCount = activeCounts.get(room.id) ?? 0;
    const hasLiveStream = streamSet.has(room.id);

    let sessionBusy = false;
    let sessionWaitingApproval = false;
    if (room.peer_sessions) {
      for (const sessionId of Object.values(room.peer_sessions)) {
        if (waitingApprovalSessionIds.has(sessionId)) {
          sessionWaitingApproval = true;
        } else if (busySessionIds.has(sessionId)) {
          sessionBusy = true;
        }
      }
    }

    let tone: RoomStatusTone = "idle";
    if (pendingApprovalCount > 0 || sessionWaitingApproval) {
      tone = "approval";
    } else if (failedDeliveryCount > 0) {
      tone = "error";
    } else if (hasLiveStream || activeDeliveryCount > 0 || sessionBusy) {
      tone = "running";
    }

    result.set(room.id, {
      tone,
      pendingApprovalCount,
      failedDeliveryCount,
      activeDeliveryCount,
      hasLiveStream,
    });
  }

  return result;
}

export interface RoomAgentSummary {
  /** Deduplicated agent IDs participating in the room (max all). */
  allIds: string[];
  /** At most 3 IDs shown in the stacked avatar row. */
  visibleIds: string[];
  /** Number of additional agents beyond the 3 visible avatars. */
  overflowCount: number;
  /** Compact short label for line 2 (e.g. "codex, claude"). */
  shortLabel: string;
}

export function getRoomAgentSummary(
  room: Pick<Room, "members" | "peer_sessions">,
  peerLookup: ReadonlyMap<string, PeerStatusSummary>,
  maxVisible = 3,
): RoomAgentSummary {
  const seen = new Set<string>();
  const allIds: string[] = [];

  const pushCandidate = (raw?: string | null) => {
    const id = raw?.trim();
    if (!id) return;
    if (NON_AGENT_IDS.has(id.toLowerCase())) return;
    if (seen.has(id)) return;
    seen.add(id);
    allIds.push(id);
  };

  if (Array.isArray(room.members)) {
    for (const member of room.members) pushCandidate(member);
  }
  if (allIds.length === 0 && room.peer_sessions) {
    for (const peerId of Object.keys(room.peer_sessions)) pushCandidate(peerId);
  }

  const visibleIds = allIds.slice(0, maxVisible);
  const overflowCount = Math.max(0, allIds.length - maxVisible);

  const labelNames = allIds.slice(0, 2).map((id) => {
    const peer = peerLookup.get(id);
    const display = peer?.display_name?.trim();
    if (!display) return id;
    return display.length > 14 ? id : display;
  });
  const shortLabel =
    allIds.length > 2
      ? `${labelNames.join(", ")} +${allIds.length - 2}`
      : labelNames.join(", ");

  return { allIds, visibleIds, overflowCount, shortLabel };
}

export function formatCompactTime(
  timestampMs: number,
  _locale: string,
  nowMs = Date.now(),
): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "";
  const date = new Date(timestampMs);
  const now = new Date(nowMs);
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  const within24h = nowMs - timestampMs >= 0 && nowMs - timestampMs < 24 * 60 * 60 * 1000;
  if (sameDay || within24h) {
    return `${hh}:${mm}`;
  }
  const mo = String(date.getMonth() + 1).padStart(2, "0");
  const dd = String(date.getDate()).padStart(2, "0");
  if (date.getFullYear() === now.getFullYear()) {
    return `${mo}/${dd}`;
  }
  return `${String(date.getFullYear()).slice(-2)}/${mo}/${dd}`;
}

export interface WorkspaceRoomGroup {
  /** Normalized `default_cwd`, or `GENERAL_WORKSPACE_KEY` (`""`) for unbound rooms. */
  key: string;
  /** Short folder name (last segment) or localized General label. */
  label: string;
  /** Full path for tooltip / creating rooms in this workspace. Empty string for General. */
  cwd: string;
  /** Active rooms sorted by `updated_at` descending. */
  rooms: Room[];
  /** Highest `updated_at` timestamp among rooms in this group. */
  latestUpdatedAt: number;
  isGeneral: boolean;
}

export interface GroupedRoomsResult {
  pinnedRooms: Room[];
  workspaceGroups: WorkspaceRoomGroup[];
  archivedRooms: Room[];
  totalMatchedCount: number;
}

export function groupRoomsByWorkspace(params: {
  rooms: readonly Room[];
  pinnedRoomIds: ReadonlySet<string>;
  query: string;
  generalLabel: string;
  peerLookup?: ReadonlyMap<string, PeerStatusSummary>;
}): GroupedRoomsResult {
  const { rooms, pinnedRoomIds, query, generalLabel, peerLookup = new Map() } = params;
  const trimmedQuery = query.trim().toLowerCase();

  const matchesQuery = (room: Room): boolean => {
    if (!trimmedQuery) return true;
    if ((room.title || "").toLowerCase().includes(trimmedQuery)) return true;
    if (room.id.toLowerCase().includes(trimmedQuery)) return true;
    const cwd = normalizeWorkspacePath(room.default_cwd);
    if (cwd && cwd.toLowerCase().includes(trimmedQuery)) return true;
    const label = extractWorkspaceLabel(cwd, generalLabel).toLowerCase();
    if (label.includes(trimmedQuery)) return true;
    if (room.members) {
      for (const memberId of room.members) {
        if (memberId.toLowerCase().includes(trimmedQuery)) return true;
        const peer = peerLookup.get(memberId);
        if (peer?.display_name?.toLowerCase().includes(trimmedQuery)) return true;
      }
    }
    return false;
  };

  const pinnedRooms: Room[] = [];
  const archivedRooms: Room[] = [];
  const groupsByKey = new Map<string, WorkspaceRoomGroup>();
  let totalMatchedCount = 0;

  for (const room of rooms) {
    if (!matchesQuery(room)) continue;
    totalMatchedCount += 1;

    if (room.archived) {
      archivedRooms.push(room);
      continue;
    }

    if (pinnedRoomIds.has(room.id)) {
      pinnedRooms.push(room);
      continue;
    }

    const displayCwd = normalizeWorkspacePath(room.default_cwd);
    const key = workspaceGroupKey(room.default_cwd);
    let group = groupsByKey.get(key);
    if (!group) {
      group = {
        key,
        label: extractWorkspaceLabel(displayCwd, generalLabel),
        cwd: displayCwd,
        rooms: [],
        latestUpdatedAt: room.updated_at || 0,
        isGeneral: key === GENERAL_WORKSPACE_KEY,
      };
      groupsByKey.set(key, group);
    } else if (!group.cwd.includes("\\") && displayCwd.includes("\\")) {
      // Prefer native backslash display path on Windows when both styles appear.
      group.cwd = displayCwd;
      group.label = extractWorkspaceLabel(displayCwd, generalLabel);
    }
    group.rooms.push(room);
    if ((room.updated_at || 0) > group.latestUpdatedAt) {
      group.latestUpdatedAt = room.updated_at || 0;
    }
  }

  const byUpdatedDesc = (a: Room, b: Room) =>
    (b.updated_at || 0) - (a.updated_at || 0) || a.id.localeCompare(b.id);

  pinnedRooms.sort(byUpdatedDesc);
  archivedRooms.sort(byUpdatedDesc);

  const workspaceGroups = [...groupsByKey.values()].map((group) => ({
    ...group,
    rooms: group.rooms.sort(byUpdatedDesc),
  }));

  workspaceGroups.sort((a, b) => {
    // Keep bound project workspaces ahead of General when both exist.
    if (a.isGeneral !== b.isGeneral) return a.isGeneral ? 1 : -1;
    if (b.latestUpdatedAt !== a.latestUpdatedAt) {
      return b.latestUpdatedAt - a.latestUpdatedAt;
    }
    return a.label.localeCompare(b.label);
  });

  return { pinnedRooms, workspaceGroups, archivedRooms, totalMatchedCount };
}

export function loadStringSetFromStorage(key: string): Set<string> {
  try {
    if (typeof localStorage === "undefined") return new Set();
    const raw = localStorage.getItem(key);
    if (!raw) return new Set();
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((item): item is string => typeof item === "string"));
  } catch {
    return new Set();
  }
}

export function saveStringSetToStorage(key: string, values: ReadonlySet<string>): void {
  try {
    if (typeof localStorage === "undefined") return;
    localStorage.setItem(key, JSON.stringify([...values]));
  } catch {
    // Ignore quota or private mode storage errors.
  }
}
