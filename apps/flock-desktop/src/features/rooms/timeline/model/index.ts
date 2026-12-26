import type { ChatMessage, MessageSearchHit } from "../../../../types";

interface HistoryWindow {
  roomId: string;
  /** Limit of the last successful read, independent of WS appends or a short result. */
  limit: 100 | 500;
  messages: readonly ChatMessage[];
  error?: Error | null;
}

type HitResolution =
  | { kind: "located"; message: ChatMessage; index: number }
  | { kind: "expand"; roomId: string; limit: 500 }
  | { kind: "standalone"; hit: MessageSearchHit; limitedContext: true }
  | { kind: "error"; hit: MessageSearchHit; error: Error };

/** Resolve against a settled snapshot. On expand, repeat with the requested room's result. */
export function resolveHit(hit: MessageSearchHit, history: HistoryWindow): HitResolution {
  const { room_id: roomId, id } = hit.message;
  if (history.roomId === roomId) {
    const index = history.messages.findIndex(m => m.room_id === roomId && m.id === id);
    if (index >= 0) return { kind: "located", index, message: history.messages[index] };
    if (history.error) return { kind: "error", hit, error: history.error };
    if (history.limit === 500) return { kind: "standalone", hit, limitedContext: true };
  }
  return { kind: "expand", roomId, limit: 500 };
}

/** Store per room in scoped view state. Null means follow the bottom. */
export interface ReadingAnchor {
  roomId: string;
  scrollTop: number;
  /** Signed row top relative to the viewport when the reader scrolled up. */
  row?: { id: string; offset: number };
}

interface TimelineLayout {
  roomId: string;
  scrollHeight: number;
  clientHeight: number;
  /** Current row tops measured from the start of the scrollable content. */
  topById: ReadonlyMap<string, number>;
}

export function restoreAnchor(anchor: ReadingAnchor | null, layout: TimelineLayout) {
  const bottom = Math.max(0, layout.scrollHeight - layout.clientHeight);
  if (!anchor || anchor.roomId !== layout.roomId) {
    return { scrollTop: bottom, followBottom: true };
  }

  // A temporarily missing row or a shorter list must not re-enable following.
  const { row } = anchor;
  const top = row && layout.topById.get(row.id);
  const target = row && top !== undefined ? top - row.offset : anchor.scrollTop;
  return { scrollTop: Math.min(bottom, Math.max(0, target)), followBottom: false };
}

/** Share one instance across cancel and retry within a backend scope. */
export function createDeliveryLock() {
  let pending: ReadonlySet<string> = new Set();
  const listeners = new Set<() => void>();
  function update(id: string, busy: boolean) {
    const next = new Set(pending);
    if (busy) next.add(id);
    else next.delete(id);
    pending = next;
    for (const listener of listeners) listener();
  }
  return {
    getSnapshot: () => pending,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    isBusy: (id: string) => pending.has(id),
    async run(id: string, action: (id: string) => Promise<unknown>): Promise<boolean> {
      if (pending.has(id)) return false;
      try {
        update(id, true);
        await action(id);
        return true;
      } finally {
        update(id, false);
      }
    },
  };
}
