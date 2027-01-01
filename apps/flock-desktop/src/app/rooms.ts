import type { RoomStore } from "../features/rooms";
import { subscribeWs } from "../runtime";
import { subscribeScope } from "../runtime/scope";
import type { Room } from "../types";

export type RoomChanges = Map<string, "activity" | "replace">;

// A cleared room can still carry a revision. An unversioned null cannot
// supersede a known summary, and a new authority can restart the sequence.
export function compareRoomSummary(a: Room, b: Room): number {
  return (a.authority_epoch ?? 0) - (b.authority_epoch ?? 0) ||
    (a.summary?.rev ?? a.summary_rev ?? -1) - (b.summary?.rev ?? b.summary_rev ?? -1);
}

export function withRoomSummary(room: Room, source: Room): Room {
  return {
    ...room,
    summary: source.summary,
    summary_rev: source.summary_rev,
    authority_epoch: source.authority_epoch,
    authority_hub_id: source.authority_hub_id,
  };
}

// A message can precede the first list and create a placeholder. It updates
// the clock only, whereas a full room event (including deletion) wins outright.
export function mergeRoomList(list: Room[], live: Room[], changes: RoomChanges): Room[] {
  if (!changes.size) return list;
  const merged = new Map(list.map(room => [room.id, room]));
  const latest = new Map(live.map(room => [room.id, room]));
  for (const [id, change] of changes) {
    const current = latest.get(id);
    const listed = merged.get(id);
    if (!current) merged.delete(id);
    else if (change === "activity" && listed) {
      merged.set(id, { ...listed, updated_at: Math.max(listed.updated_at, current.updated_at) });
    } else merged.set(id, current);
  }
  return [...merged.values()];
}

// Both routes consume the same per-scope reducer. React can detach and reattach
// this effect in StrictMode, so only a retired scope permanently disposes it.
export function bindRoomStore(store: RoomStore) {
  const stop = subscribeWs(store.dispatch);
  const detach = subscribeScope(store.dispose);
  return () => {
    stop();
    detach();
  };
}
