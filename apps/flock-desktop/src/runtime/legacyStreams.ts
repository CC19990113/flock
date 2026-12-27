import type { LiveStreamState, StreamDeltaPayload } from "../types";

// The existing reducer stays active until the rooms cutover. Only the mounted
// room view subscribes to this high-frequency snapshot.
export function createLegacyStreams() {
  type Streams = Record<string, LiveStreamState>;
  let value: Streams = {};
  const listeners = new Set<() => void>();
  function update(change: (previous: Streams) => Streams) {
    const next = change(value);
    if (value === next) return;
    value = next;
    for (const listener of listeners) listener();
  }
  return {
    getSnapshot: () => value,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    append: (delta: StreamDeltaPayload) => update((prev) => mergeStreamDelta(prev, delta)),
    update,
  };
}

function mergeStreamDelta(
  prev: Record<string, LiveStreamState>,
  delta: StreamDeltaPayload
): Record<string, LiveStreamState> {
  const roomId = delta.room_id?.trim();
  if (!roomId) return prev;

  const key = delta.message_id
    ? `${delta.peer_id}:msg:${delta.message_id}`
    : `${delta.peer_id}:${delta.session_id}`;
  const now = Date.now();
  const existing: LiveStreamState = prev[key] ?? {
    key,
    peer_id: delta.peer_id,
    session_id: delta.session_id,
    room_id: roomId,
    message_id: delta.message_id ?? null,
    text: "",
    steps: [],
    updated_at: now,
  };

  const kind = delta.kind ?? "text";
  let nextText = existing.text;
  const nextSteps = [...existing.steps];

  if (kind === "text") {
    nextText += delta.delta;
  } else if (kind === "thinking") {
    if (delta.delta) {
      const last = nextSteps[nextSteps.length - 1];
      if (last && last.kind === "thinking") {
        nextSteps[nextSteps.length - 1] = {
          ...last,
          text: (last.text ?? "") + delta.delta,
          time: now,
        };
      } else {
        nextSteps.push({
          seq: nextSteps.length + 1,
          time: now,
          kind: "thinking",
          text: delta.delta,
        });
      }
    }
  } else if (kind === "tool_call") {
    const callId = delta.call_id ?? null;
    const matchIdx =
      callId !== null
        ? nextSteps.findIndex((s) => s.kind === "tool_call" && s.call_id === callId)
        : -1;
    if (matchIdx !== -1) {
      const target = nextSteps[matchIdx];
      nextSteps[matchIdx] = {
        ...target,
        tool_name: delta.tool_name || target.tool_name,
        tool_input: delta.tool_input
          ? (target.tool_input ?? "") + delta.tool_input
          : target.tool_input,
        time: now,
      };
    } else {
      nextSteps.push({
        seq: nextSteps.length + 1,
        time: now,
        kind: "tool_call",
        call_id: callId,
        tool_name: delta.tool_name ?? "tool",
        tool_input: delta.tool_input ?? null,
      });
    }
  } else if (kind === "tool_result") {
    const callId = delta.call_id ?? null;
    let matchIdx =
      callId !== null
        ? nextSteps.findIndex((s) => s.kind === "tool_call" && s.call_id === callId)
        : -1;
    if (matchIdx === -1 && delta.tool_name) {
      for (let i = nextSteps.length - 1; i >= 0; i--) {
        if (
          nextSteps[i].kind === "tool_call" &&
          nextSteps[i].tool_name === delta.tool_name &&
          nextSteps[i].tool_output == null
        ) {
          matchIdx = i;
          break;
        }
      }
    }
    if (matchIdx !== -1) {
      const target = nextSteps[matchIdx];
      nextSteps[matchIdx] = {
        ...target,
        tool_output: delta.tool_output ?? target.tool_output ?? "",
        is_error: delta.is_error ?? target.is_error,
        time: now,
      };
    } else {
      nextSteps.push({
        seq: nextSteps.length + 1,
        time: now,
        kind: "tool_result",
        call_id: callId,
        tool_name: delta.tool_name ?? null,
        tool_output: delta.tool_output ?? "",
        is_error: delta.is_error ?? null,
      });
    }
  }

  return {
    ...prev,
    [key]: {
      ...existing,
      session_id: delta.session_id || existing.session_id,
      room_id: roomId,
      text: nextText,
      steps: nextSteps,
      updated_at: now,
    },
  };
}
