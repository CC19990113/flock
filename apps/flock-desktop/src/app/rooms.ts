import type { RoomStore } from "../features/rooms";
import { subscribeWs } from "../runtime";
import { subscribeScope } from "../runtime/scope";
import type { Room } from "../types";

export type RoomChanges = Map<string, "activity" | "replace">;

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
