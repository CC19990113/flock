import type { CommandLogEntry, CommandLogsResponse, WsUiEvent } from "../types";
import { getScopeId, subscribeScope } from "./scope";

type LogEvent = Extract<WsUiEvent, { type: "command_logged" | "command_logs_cleared" }>;
export interface CommandLogFrame {
  liveEntry: CommandLogEntry | null;
  clearSignal: number;
}

// LogsView reads the API directly and ignores pushes while its list is null.
// Observe its own first successful read, without starting a second request.
let legacyReader: { ready: () => void; revision: number } | undefined;

export function waitForCommandLogPage(ready: () => void) {
  const reader = { ready, revision: 0 };
  legacyReader = reader;
  const cancel = () => {
    if (legacyReader === reader) legacyReader = undefined;
  };
  const detach = subscribeScope(cancel);
  return () => {
    cancel();
    detach();
  };
}

export function trackCommandLogRead(read: Promise<CommandLogsResponse>) {
  const reader = legacyReader;
  if (!reader) return read;
  const revision = ++reader.revision;
  const resume = () => {
    if (legacyReader !== reader || reader.revision !== revision) return;
    legacyReader = undefined;
    reader.ready();
  };
  // Let the caller awaiting this same promise enqueue its initial list first.
  // A failed read still rejects in LogsView; keep waiting for a successful retry.
  void read.then(() => queueMicrotask(resume), () => {});
  return read;
}

// The pages accept one event per commit. Keep the head until the route
// acknowledges that specific frame, even if more WS messages arrive first.
export function createCommandLogQueue(scopeId: number) {
  const pending: CommandLogFrame[] = [];
  let deliver: ((frame: CommandLogFrame) => void) | undefined;
  let clearSeq = 0;

  function next() {
    if (scopeId === getScopeId() && pending.length) deliver?.(pending[0]);
  }

  return {
    enqueue(event: LogEvent) {
      if (scopeId !== getScopeId()) return;
      if (event.type === "command_logs_cleared") {
        // No mounted list to clear. Never replay stale entries or invalidate
        // the next mount's fresh history request with an old clear signal.
        if (!deliver) {
          pending.length = 0;
          return;
        }
        pending.push({ liveEntry: null, clearSignal: ++clearSeq });
      } else {
        pending.push({ liveEntry: event.payload, clearSignal: 0 });
      }
      if (pending.length === 1) next();
    },
    subscribe(listener: (frame: CommandLogFrame) => void) {
      deliver = listener;
      next();
      return () => {
        if (deliver !== listener) return;
        deliver = undefined;
        // Navigation may interrupt a burst before its clear was committed.
        for (let i = pending.length - 1; i >= 0; i--) {
          if (!pending[i].clearSignal) continue;
          pending.splice(0, i + 1);
          break;
        }
      };
    },
    acknowledge(frame: CommandLogFrame) {
      if (pending[0] !== frame) return;
      pending.shift();
      // Break nested effect updates for bursts longer than React's depth limit.
      if (pending.length) queueMicrotask(next);
    },
    dispose() {
      deliver = undefined;
      pending.length = 0;
    },
  };
}
