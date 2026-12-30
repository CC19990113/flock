import type { Room, TargetRoute } from "../../types";
import type { ScheduleDialogPrefill } from "../schedules/ScheduleDialog";

function roomTargetIds(room: Room) {
  const candidates = room.members ?? Object.keys(room.peer_sessions ?? {});
  const seen = new Set<string>();
  const ids: string[] = [];
  for (const candidate of candidates) {
    const peerId = candidate.trim();
    if (!peerId || peerId.toLowerCase() === "human" || seen.has(peerId)) continue;
    seen.add(peerId);
    ids.push(peerId);
  }
  return ids;
}

export function buildRoomSchedulePrefill(room: Room): ScheduleDialogPrefill {
  const targets: TargetRoute[] = roomTargetIds(room).map(peer_id => {
    const pinnedId = room.peer_sessions?.[peer_id]?.trim();
    return {
      peer_id,
      session_strategy: pinnedId
        ? { kind: "existing", session_id: pinnedId, fallback_to_new: true }
        : { kind: "auto" },
    };
  });
  return {
    room_mode: "reuse_bound_room",
    room_id: room.id,
    default_cwd: room.default_cwd?.trim() || undefined,
    targets,
  };
}
