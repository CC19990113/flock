import type {
  ChatMessage, LiveStreamState, StreamDeltaPayload, WorkRecordStep, WsUiEvent,
} from "../../../../types";
import { appendDelta } from "./delta";

type RoomStream = LiveStreamState & { readonly rowKey: string };

export interface RoomSnapshot {
  readonly roomId: string | null;
  readonly liveStreams: Readonly<Record<string, RoomStream>>;
  readonly recentWorkRecords: Readonly<Record<string, WorkRecordStep[]>>;
  /** Only matched messages inherit a row key. Keep it after the list catches up. */
  readonly messageKeys: Readonly<Record<string, string>>;
  /** Matched finals awaiting the controller's React commit, never a second history. */
  readonly pendingMessages: readonly ChatMessage[];
}

interface RoomState {
  snapshot: RoomSnapshot;
  started: Map<string, number>;
  seenMessages: Set<string>;
  closedRequests: Set<string>;
}

const empty: RoomSnapshot = Object.freeze({
  roomId: null,
  liveStreams: Object.freeze({}),
  recentWorkRecords: Object.freeze({}),
  messageKeys: Object.freeze({}),
  pendingMessages: Object.freeze([]),
});

function streamKey(room: string, peer: string, session: string, request: string | null) {
  return JSON.stringify([room, peer, session, request]);
}

function match(
  room: RoomState,
  message: ChatMessage,
  session: string | undefined,
  reply: string | undefined,
  history: boolean,
): RoomStream | undefined {
  const candidates = Object.values(room.snapshot.liveStreams)
    .filter(stream => stream.peer_id === message.from_peer);

  if (reply) {
    const exact = candidates.filter(stream => stream.message_id === reply);
    if (exact.length) {
      const compatible = session ? exact.filter(stream => stream.session_id === session) : exact;
      // A session conflict or ambiguous reply must not fall through to a different request.
      return compatible.length === 1 ? compatible[0] : undefined;
    }
  }

  // A historical page may contain many previous turns of the same session.
  // Only live completions can use the weaker session signal.
  if (history || !session) return;
  const sameSession = candidates.filter(stream => stream.session_id === session);
  if (sameSession.length !== 1) return;
  const candidate = sameSession[0];
  if (reply && candidate.message_id) return;
  const started = room.started.get(candidate.key);
  if (started === undefined || !Number.isFinite(message.created_at) || message.created_at < started) return;
  return candidate;
}

/**
 * One instance per desktop scope. The owner supplies decoded events and
 * successful message reads. No socket, global listener or expiry timer is started.
 */
export function createRoomStore(now: () => number = Date.now) {
  const rooms = new Map<string, RoomState>();
  const listeners = new Map<string, Set<() => void>>();
  let nextTurn = 0;
  let disposed = false;

  function getSnapshot(roomId: string): RoomSnapshot {
    return rooms.get(roomId)?.snapshot ?? empty;
  }

  function subscribe(roomId: string, listener: () => void): () => void {
    if (disposed) return () => {};
    const group = listeners.get(roomId) ?? new Set<() => void>();
    listeners.set(roomId, group);
    const entry = () => listener();
    group.add(entry);
    return () => {
      if (group.delete(entry) && !group.size) listeners.delete(roomId);
    };
  }

  function notify(roomId: string) {
    const group = listeners.get(roomId);
    if (!group) return;
    for (const listener of [...group]) {
      if (!disposed && group.has(listener)) listener();
    }
  }

  function getRoom(id: string): RoomState {
    let room = rooms.get(id);
    if (!room) {
      room = { snapshot: empty, started: new Map(), seenMessages: new Set(), closedRequests: new Set() };
      rooms.set(id, room);
    }
    return room;
  }

  function applyDelta(delta: StreamDeltaPayload) {
    const roomId = delta.room_id?.trim();
    const { peer_id, session_id, kind } = delta;
    if (!roomId || !peer_id.trim() || !session_id.trim() || kind === "status") return;
    if ((!kind || kind === "text" || kind === "thinking") && !delta.delta) return;
    const request = delta.message_id?.trim() || null;
    const key = streamKey(roomId, peer_id, session_id, request);
    const room = getRoom(roomId);
    if (request && room.closedRequests.has(key)) return;

    const { liveStreams } = room.snapshot;
    const time = now();
    const current = liveStreams[key];
    if (!current) room.started.set(key, time);
    const next = appendDelta(current ?? {
      key, peer_id, session_id, room_id: roomId, message_id: request,
      text: "", steps: [], updated_at: time,
    }, delta, time);
    // Uncorrelated turns can reuse the exact same transport key.
    const rowKey = current?.rowKey ?? `stream:${++nextTurn}:${key}`;
    room.snapshot = {
      ...room.snapshot, roomId,
      liveStreams: { ...liveStreams, [key]: { ...next, rowKey } },
    };
    notify(roomId);
  }

  function complete(message: ChatMessage, history: boolean) {
    const roomId = message.room_id?.trim();
    if (!roomId || !message.id.trim() || !message.from_peer.trim()) return;
    const room = getRoom(roomId);
    // Remember even unresolved IDs before matching. A replay after one of two
    // candidates finishes must not become a newly "unique" session completion.
    if (room.seenMessages.has(message.id)) return;
    room.seenMessages.add(message.id);

    const session = message.from_session?.trim() || undefined;
    const reply = message.reply_to?.trim() || undefined;
    const stream = match(room, message, session, reply, history);
    const requestId = reply ?? stream?.message_id;
    const sessionId = session ?? stream?.session_id;
    if (requestId && sessionId) {
      const key = streamKey(roomId, message.from_peer, sessionId, requestId);
      if (room.closedRequests.has(key)) return;
      room.closedRequests.add(key);
    }
    if (!stream) return;

    const liveStreams = { ...room.snapshot.liveStreams };
    delete liveStreams[stream.key];
    room.started.delete(stream.key);
    const records = room.snapshot.recentWorkRecords;
    room.snapshot = {
      roomId,
      liveStreams,
      recentWorkRecords: stream.steps.length ? { ...records, [message.id]: stream.steps } : records,
      messageKeys: { ...room.snapshot.messageKeys, [message.id]: stream.rowKey },
      pendingMessages: [...room.snapshot.pendingMessages, message],
    };
    if (!history) notify(roomId);
  }

  function dispatch(event: WsUiEvent): void {
    if (disposed) return;
    switch (event.type) {
      case "stream_delta":
        applyDelta(event.payload);
        break;
      case "message_created":
        complete(event.payload, false);
        break;
      case "room_deleted": {
        const id = event.payload.id;
        const previous = getSnapshot(id);
        rooms.delete(id);
        if (previous !== empty) notify(id);
        break;
      }
      // Session idle/offline and UI snapshots have no per-turn completion identity.
    }
  }

  function reconcile(roomId: string, messages: readonly ChatMessage[]): void {
    if (disposed) return;
    const previous = getSnapshot(roomId);
    for (const message of messages) {
      if (message.room_id === roomId) complete(message, true);
    }
    if (previous !== getSnapshot(roomId)) notify(roomId);
  }

  // Release a handoff only after the view has committed the corresponding DTO.
  function acknowledge(roomId: string, messages: readonly ChatMessage[]): void {
    const room = rooms.get(roomId);
    if (!room?.snapshot.pendingMessages.length) return;
    const ids = new Set(messages.filter(m => m.room_id === roomId).map(m => m.id));
    const pendingMessages = room.snapshot.pendingMessages.filter(m => !ids.has(m.id));
    if (pendingMessages.length === room.snapshot.pendingMessages.length) return;
    room.snapshot = { ...room.snapshot, pendingMessages };
    notify(roomId);
  }

  function expireBefore(cutoffMs: number): void {
    for (const [roomId, room] of rooms) {
      const expired = Object.values(room.snapshot.liveStreams).filter(s => s.updated_at < cutoffMs);
      const pendingMessages = room.snapshot.pendingMessages.filter(m => m.created_at >= cutoffMs);
      if (!expired.length && pendingMessages.length === room.snapshot.pendingMessages.length) continue;
      const liveStreams = { ...room.snapshot.liveStreams };
      for (const stream of expired) {
        delete liveStreams[stream.key];
        room.started.delete(stream.key);
      }
      room.snapshot = { ...room.snapshot, liveStreams, pendingMessages };
      notify(roomId);
    }
  }

  return {
    getSnapshot,
    subscribe,
    dispatch,
    reconcile,
    acknowledge,
    expireBefore,
    dispose() {
      disposed = true;
      rooms.clear();
      listeners.clear();
    },
  };
}

export type RoomStore = ReturnType<typeof createRoomStore>;
