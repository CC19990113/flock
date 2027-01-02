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
  // A null entry is final. Other entries can only gain an explicit reply.
  seenMessages: Map<string, { peer: string; session?: string } | null>;
  closedRequests: Map<string, string>;
  settled: Set<string>;
}

// One expanded history window plus room for live arrivals. Pending rows
// own their keys and steps until the view commits or the handoff expires.
const RECORD_LIMIT = 512;
const REPLAY_LIMIT = 1024;

function trimReplays(room: RoomState) {
  const { pendingMessages } = room.snapshot;
  if (Math.max(room.seenMessages.size, room.closedRequests.size) <= REPLAY_LIMIT) return;
  const pinned = new Set(pendingMessages.map(message => message.id));
  for (const id of room.seenMessages.keys()) {
    if (room.seenMessages.size <= REPLAY_LIMIT) break;
    if (!pinned.has(id)) room.seenMessages.delete(id);
  }
  for (const [key, id] of room.closedRequests) {
    if (room.closedRequests.size <= REPLAY_LIMIT) break;
    if (!pinned.has(id)) room.closedRequests.delete(key);
  }
}

function release(room: RoomState, done: (message: ChatMessage) => boolean) {
  const pendingMessages = room.snapshot.pendingMessages.filter(message => {
    if (!done(message)) return true;
    room.settled.add(message.id);
    return false;
  });
  if (pendingMessages.length === room.snapshot.pendingMessages.length) return false;
  room.snapshot = { ...room.snapshot, pendingMessages };
  if (room.settled.size > RECORD_LIMIT) {
    const messageKeys = { ...room.snapshot.messageKeys };
    const recentWorkRecords = { ...room.snapshot.recentWorkRecords };
    for (const id of room.settled) {
      if (room.settled.size <= RECORD_LIMIT) break;
      room.settled.delete(id);
      delete messageKeys[id];
      delete recentWorkRecords[id];
    }
    room.snapshot = { ...room.snapshot, messageKeys, recentWorkRecords };
  }
  trimReplays(room);
  return true;
}

const empty: RoomSnapshot = Object.freeze({
  roomId: null,
  liveStreams: Object.freeze({}),
  recentWorkRecords: Object.freeze({}),
  messageKeys: Object.freeze({}),
  pendingMessages: Object.freeze([]),
});

function clean(value: unknown) {
  return typeof value === "string" ? value.trim() : "";
}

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
  const channel = clean(message.channel_id) || "main";
  const candidates = Object.values(room.snapshot.liveStreams)
    .filter(stream => stream.peer_id === message.from_peer && (!stream.channel_id || stream.channel_id === channel));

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
      room = {
        snapshot: empty, started: new Map(), seenMessages: new Map(),
        closedRequests: new Map(), settled: new Set(),
      };
      rooms.set(id, room);
    }
    return room;
  }

  function applyDelta(delta: StreamDeltaPayload) {
    const roomId = clean(delta?.room_id);
    const peer_id = clean(delta?.peer_id);
    const session_id = clean(delta?.session_id);
    if (!roomId || !peer_id || !session_id || delta.kind === "status") return;
    if (delta.message_id != null && typeof delta.message_id !== "string") return;
    if ((!delta.kind || delta.kind === "text" || delta.kind === "thinking") &&
        (typeof delta.delta !== "string" || !delta.delta)) return;
    const request = clean(delta.message_id) || null;
    const channel = clean(delta.channel_id);
    // A request ID is unique within a room. Session-only turns need a
    // channel discriminator when several channels share the same session.
    const key = !request && channel ? JSON.stringify([roomId, peer_id, session_id, null, channel])
      : streamKey(roomId, peer_id, session_id, request);
    const room = getRoom(roomId);
    if (request && room.closedRequests.has(key)) return;

    const { liveStreams } = room.snapshot;
    const time = now();
    const current = liveStreams[key];
    if (current?.channel_id && channel && current.channel_id !== channel) return;
    if (!current) room.started.set(key, time);
    const next = appendDelta(current ?? {
      key, peer_id, session_id, room_id: roomId, message_id: request,
      text: "", steps: [], updated_at: time,
    }, delta, time);
    // Uncorrelated turns can reuse the exact same transport key.
    const rowKey = current?.rowKey ?? `stream:${++nextTurn}:${key}`;
    room.snapshot = {
      ...room.snapshot, roomId,
      liveStreams: { ...liveStreams, [key]: { ...next, rowKey, ...(channel && { channel_id: channel }) } },
    };
    notify(roomId);
  }

  function complete(message: ChatMessage, history: boolean) {
    const roomId = clean(message?.room_id);
    const id = clean(message?.id);
    const peer = clean(message?.from_peer);
    if (!roomId || !id || !peer ||
        (message.from_session != null && typeof message.from_session !== "string") ||
        (message.reply_to != null && typeof message.reply_to !== "string")) return;
    const session = clean(message.from_session) || undefined;
    const reply = clean(message.reply_to) || undefined;
    const room = getRoom(roomId);
    const previous = room.seenMessages.get(id);
    // Never resolve a repeated, ambiguous session-only event just because
    // another request finished. Only stronger evidence can upgrade it.
    if (previous === null || (previous && (!reply || previous.peer !== peer ||
        (previous.session && session && previous.session !== session)))) return;
    if (roomId !== message.room_id || id !== message.id || peer !== message.from_peer) {
      message = { ...message, room_id: roomId, id, from_peer: peer };
    }
    const stream = match(room, message, session ?? previous?.session, reply, history || !!previous);
    if (previous && !stream) return;
    const requestId = reply ?? stream?.message_id;
    const sessionId = session ?? stream?.session_id;
    if (requestId && sessionId) {
      const key = streamKey(roomId, message.from_peer, sessionId, requestId);
      const liveChannel = room.snapshot.liveStreams[key]?.channel_id;
      if (liveChannel && liveChannel !== (clean(message.channel_id) || "main")) return;
      if (room.closedRequests.has(key)) return;
      room.closedRequests.set(key, id);
    }
    room.seenMessages.set(id, stream || reply ? null : { peer, session });
    if (!stream) {
      trimReplays(room);
      return;
    }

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
    trimReplays(room);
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
      if (clean(message?.room_id) === roomId) complete(message, true);
    }
    if (previous !== getSnapshot(roomId)) notify(roomId);
  }

  // Release a handoff only after the view has committed the corresponding DTO.
  function acknowledge(roomId: string, messages: readonly ChatMessage[]): void {
    const room = rooms.get(roomId);
    if (!room?.snapshot.pendingMessages.length) return;
    const ids = new Set(messages.filter(m => clean(m?.room_id) === roomId).map(m => clean(m.id)));
    if (release(room, m => ids.has(m.id))) notify(roomId);
  }

  function expireBefore(cutoffMs: number): void {
    for (const [roomId, room] of rooms) {
      const expired = Object.values(room.snapshot.liveStreams).filter(s => s.updated_at < cutoffMs);
      const released = release(room, m => !(m.created_at >= cutoffMs));
      if (!expired.length && !released) continue;
      const liveStreams = { ...room.snapshot.liveStreams };
      for (const stream of expired) {
        delete liveStreams[stream.key];
        room.started.delete(stream.key);
      }
      room.snapshot = { ...room.snapshot, liveStreams };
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
