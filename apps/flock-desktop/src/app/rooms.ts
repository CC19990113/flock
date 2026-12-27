import type { RoomStore } from "../features/rooms";
import { subscribeWs } from "../runtime";
import { subscribeScope } from "../runtime/scope";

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
