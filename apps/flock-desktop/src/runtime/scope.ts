import type { Navigate, Unsubscribe, WsListener } from "../contracts/desktop";
import type { WsUiEvent } from "../types";

// API code signals changes by generation. No credential or URL enters the UI cache.
let generation = 0;
let processId: number | undefined;
const observers = new Set<() => void>();
const listeners = new Set<WsListener>();
let navigator: Navigate | undefined;

export const getScopeId = () => generation;

export function subscribeScope(observer: () => void): Unsubscribe {
  observers.add(observer);
  return () => observers.delete(observer);
}

export function resetScope(): void {
  generation++;
  processId = undefined;
  navigator = undefined;
  listeners.clear();
  for (const observer of [...observers]) observer();
}

export function observeProcess(pid: number): void {
  if (processId !== undefined && processId !== pid) resetScope();
  processId = pid;
}

export function bindNavigation(handler: Navigate): Unsubscribe {
  navigator = handler;
  return () => {
    if (navigator === handler) navigator = undefined;
  };
}

export const navigate: Navigate = (target) => {
  if (!navigator) throw new Error("Desktop navigation is not mounted");
  navigator(target);
};

export function subscribeWs(listener: WsListener): Unsubscribe {
  // Unsubscribing a previous generation must not detach a re-used callback.
  const subscription: WsListener = (event) => listener(event);
  listeners.add(subscription);
  return () => listeners.delete(subscription);
}

// Only the owner of the existing socket publishes. A bad subscriber must not
// suppress the old reducers or prevent delivery to other domains.
export function publishWs(scopeId: number, event: WsUiEvent): void {
  if (scopeId !== generation) return;
  for (const listener of [...listeners]) {
    if (!listeners.has(listener)) continue;
    try {
      listener(event);
    } catch {
      console.error("Desktop WS subscriber failed", event.type);
    }
  }
}
