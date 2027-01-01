import { useCallback, useEffect, useMemo, useSyncExternalStore } from "react";
import type { ChatMessage, LiveStreamState, WorkRecordStep } from "../../../../types";
import type { RoomSnapshot, RoomStore } from "../model";

export { createRoomStore, type RoomSnapshot, type RoomStore } from "../model";

export type RoomItem =
  | { kind: "stream"; key: string; stream: LiveStreamState; steps: WorkRecordStep[] }
  | { kind: "message"; key: string; message: ChatMessage; steps?: WorkRecordStep[] };

/** Subscribe to one room of the shell-owned store. No transport lifecycle here. */
export function useRoomSnapshot(store: RoomStore, roomId: string): RoomSnapshot {
  const subscribe = useCallback(
    (listener: () => void) => store.subscribe(roomId, listener), [store, roomId],
  );
  const read = useCallback(() => store.getSnapshot(roomId), [store, roomId]);
  return useSyncExternalStore(subscribe, read, read);
}

export function orderedRoomMessages(roomId: string, messages: readonly ChatMessage[], pending: readonly ChatMessage[] = []) {
  const byId = new Map<string, ChatMessage>();
  for (const message of messages) {
    if (message?.room_id === roomId && typeof message.id === "string" && message.id.trim()) {
      byId.set(message.id, message);
    }
  }
  // Pending handoffs may precede a partial commit. Keep the Hub's order
  // among all committed ties, even while another message is in flight.
  const handoffs = new Map<string, ChatMessage>();
  for (const message of pending) {
    if (message.room_id === roomId && !byId.has(message.id)) handoffs.set(message.id, message);
  }
  return [...handoffs.values(), ...byId.values()].sort((a, b) => {
    const left = Number.isFinite(a.created_at) ? a.created_at : Infinity;
    const right = Number.isFinite(b.created_at) ? b.created_at : Infinity;
    return left === right ? 0 : left - right;
  });
}

function messageRows(
  roomId: string,
  messages: readonly ChatMessage[],
  pending: RoomSnapshot["pendingMessages"],
  keys: RoomSnapshot["messageKeys"],
  records: RoomSnapshot["recentWorkRecords"],
): RoomItem[] {
  const rows: RoomItem[] = [];
  for (const message of orderedRoomMessages(roomId, messages, pending)) {
    const key = Object.hasOwn(keys, message.id)
      ? keys[message.id]
      : JSON.stringify(["message", roomId, message.id]);
    const steps = Object.hasOwn(records, message.id) ? records[message.id] : undefined;
    rows.push({ kind: "message", key, message, steps });
  }
  return rows;
}

function withStreams(rows: RoomItem[], streams: RoomSnapshot["liveStreams"]): RoomItem[] {
  return rows.concat(Object.values(streams).map((stream): RoomItem => ({
    kind: "stream", key: stream.rowKey, stream, steps: stream.steps,
  })));
}

/** Use item.key on a single MessageItem sibling list for both variants. */
export function selectRoomItems(
  roomId: string,
  messages: readonly ChatMessage[],
  snapshot: RoomSnapshot,
): RoomItem[] {
  if (snapshot.roomId !== roomId) return messageRows(roomId, messages, [], {}, {});
  const { pendingMessages, messageKeys, recentWorkRecords, liveStreams } = snapshot;
  return withStreams(messageRows(roomId, messages, pendingMessages, messageKeys, recentWorkRecords), liveStreams);
}

export function useRoomItems(
  store: RoomStore,
  roomId: string,
  messages: readonly ChatMessage[],
): RoomItem[] {
  const { pendingMessages, messageKeys, recentWorkRecords, liveStreams } = useRoomSnapshot(store, roomId);
  // Text deltas only replace liveStreams. Reuse the sorted history and its row objects.
  const history = useMemo(
    () => messageRows(roomId, messages, pendingMessages, messageKeys, recentWorkRecords),
    [roomId, messages, pendingMessages, messageKeys, recentWorkRecords],
  );
  useEffect(() => {
    if (pendingMessages.length) store.acknowledge(roomId, messages);
  }, [store, roomId, messages, pendingMessages]);
  return useMemo(() => withStreams(history, liveStreams), [history, liveStreams]);
}
