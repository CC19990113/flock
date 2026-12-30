import { useLayoutEffect, useRef } from "react";
import { getAuthToken, getWsUrl, initDaemonUrls, isTauriEnv } from "../api";
import { decodeWsEvent } from "../runtime/decode";
import { getScopeId, publishWs, subscribeScope } from "../runtime/scope";
import type { WsUiEvent } from "../types";

interface Connection {
  scopeId: number;
  sleeping: boolean;
  receive: (event: WsUiEvent) => void;
  refreshAll: (options: { includeSessions: boolean; passive: boolean }) => Promise<void>;
  pollModules?: () => Promise<void>;
  retireReads: () => void;
  setOnline: (online: boolean) => void;
  setReconnecting: (reconnecting: boolean) => void;
  setAuthSyncing: (syncing: boolean) => void;
  setWebUnlockReady: (ready: boolean) => void;
}

// Sequence numbers belong to the envelope of one socket. Payload counters
// (e.g. command log seq) are independent and old hubs can omit sequencing.
function envelopeSequence(frame: Record<string, unknown>) {
  const value = frame.seq ?? frame.sequence;
  if (value === undefined) return undefined;
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

export function useHubEvents(options: Connection) {
  const { scopeId, pollModules } = options;
  // Installs started by another client (or still running after a local timeout)
  // need progress updates, but shouldn't force a full desktop refresh.
  useLayoutEffect(() => {
    if (!pollModules) return;
    const poll = setInterval(() => {
      if (scopeId === getScopeId()) void pollModules();
    }, 2000);
    return () => clearInterval(poll);
  }, [pollModules, scopeId]);
  const latest = useRef(options);
  useLayoutEffect(() => { latest.current = options; });

  useLayoutEffect(() => {
    let stopped = false;
    let socket: WebSocket | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let deadline: ReturnType<typeof setTimeout> | undefined;
    let poll: ReturnType<typeof setInterval> | undefined;
    let delay = 1000;
    let snapshotCapable = false;
    let awaitingSnapshot = false;
    const current = () => !stopped && getScopeId() === scopeId;
    const refresh = (includeSessions: boolean) => {
      void latest.current.refreshAll({ includeSessions, passive: true });
    };

    function release() {
      const previous = socket;
      socket = undefined;
      clearTimeout(deadline);
      if (!previous) return;
      previous.onopen = previous.onclose = previous.onerror = null;
      previous.onmessage = () => {};
      previous.close();
    }

    function reconnect(lostHistory = false) {
      if (!current() || retry !== undefined) return;
      release();
      const state = latest.current;
      state.retireReads();
      state.setOnline(false);
      state.setReconnecting(true);
      // A normal close also loses events. Once this hub has sent a snapshot,
      // require a new one before resuming fan-out. Older delta-only hubs can
      // still use their existing HTTP bootstrap until they report a gap.
      awaitingSnapshot ||= snapshotCapable || lostHistory;
      if (lostHistory) refresh(true);
      retry = setTimeout(() => {
        retry = undefined;
        void connect();
      }, delay);
      delay = Math.min(5000, delay * 1.5);
    }

    async function connect() {
      if (!current()) return;
      try {
        await initDaemonUrls();
      } catch {
        if (current()) reconnect();
        return;
      }
      if (!current()) return;
      const state = latest.current;
      if (!isTauriEnv()) {
        state.setWebUnlockReady(true);
        if (!getAuthToken()) return;
      }
      if (poll === undefined) {
        refresh(true);
        poll = setInterval(() => {
          if (current() && !latest.current.sleeping) refresh(false);
        }, 60_000);
      }
      let ws: WebSocket;
      try {
        ws = new WebSocket(getWsUrl());
      } catch {
        reconnect();
        return;
      }
      socket = ws;
      const active = () => current() && socket === ws;
      let sequence: number | undefined;
      deadline = setTimeout(() => { if (active()) reconnect(); }, 30_000);
      ws.onopen = () => {
        if (!active()) return;
        if (awaitingSnapshot) {
          refresh(false);
          return;
        }
        clearTimeout(deadline);
        latest.current.setOnline(true);
        latest.current.setReconnecting(false);
        latest.current.setAuthSyncing(false);
        refresh(false);
      };
      ws.onerror = ws.onclose = () => { if (active()) reconnect(); };
      ws.onmessage = ({ data }) => {
        if (!active()) return;
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(data);
        } catch {
          return;
        }
        if (!frame || typeof frame !== "object") return;
        if (frame.type === "lagged" || frame.type === "Lagged") {
          reconnect(true);
          return;
        }
        const event = decodeWsEvent(frame);
        if (!event || (awaitingSnapshot && event.type !== "snapshot")) return;
        const next = envelopeSequence(frame);
        if (next === null) return;
        if (sequence !== undefined && next !== undefined) {
          if (next <= sequence) return;
          if (next !== sequence + 1 && event.type !== "snapshot") {
            reconnect(true);
            return;
          }
        }
        if (event.type === "snapshot") {
          snapshotCapable = true;
          awaitingSnapshot = false;
          clearTimeout(deadline);
        }
        delay = 1000;
        sequence = next ?? sequence;
        publishWs(scopeId, event);
        if (active()) latest.current.receive(event);
      };
    }

    function stop() {
      stopped = true;
      clearInterval(poll);
      clearTimeout(retry);
      release();
    }
    const detach = subscribeScope(stop);
    void connect();
    return () => { detach(); stop(); };
  }, [scopeId]);
}
