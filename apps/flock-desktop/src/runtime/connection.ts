import { useEffect, useLayoutEffect, useRef } from "react";
import { toast } from "sonner";
import { api, getAuthToken, getWsUrl, hasAdminToken, initDaemonUrls, isTauriEnv } from "../api";
import type { WsListener } from "../contracts/desktop";
import { decodeWsEvent } from "./decode";
import { getScopeId, publishWs } from "./scope";
import { startSerialPoll } from "./polling";

interface ConnectionOptions {
  scopeId: number;
  sleeping: boolean;
  receive: WsListener;
  setOnline: (value: boolean) => void;
  setReconnecting: (value: boolean) => void;
  setAuthSyncing: (value: boolean) => void;
  setWebUnlockReady: (value: boolean) => void;
  refreshAll: (options: { includeSessions: boolean; passive: boolean }) => Promise<void>;
}

// A render, locale change or view switch updates the handlers, never the transport.
export function useConnection(options: ConnectionOptions) {
  const { scopeId } = options;
  const handlers = useRef(options);
  useLayoutEffect(() => { handlers.current = options; });
  useEffect(() => {
    const { setOnline, setAuthSyncing, setReconnecting, setWebUnlockReady } = handlers.current;
    let disposed = false;
    let connected = false;
    let socket: WebSocket | undefined;
    let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
    let backoff = 1000;
    const inactive = () => disposed || scopeId !== getScopeId();
    const refresh = (includeSessions: boolean) =>
      handlers.current.refreshAll({ includeSessions, passive: true });

    function reconnect() {
      if (inactive() || reconnectTimer !== undefined) return;
      reconnectTimer = setTimeout(() => {
        reconnectTimer = undefined;
        backoff = Math.min(5000, Math.round(backoff * 1.5));
        void connect();
      }, backoff);
    }

    async function connect() {
      if (inactive() || socket) return;
      try {
        if (isTauriEnv() && (!getAuthToken() || !hasAdminToken())) {
          await initDaemonUrls();
          if (inactive()) return;
        }
        socket = new WebSocket(getWsUrl());
      } catch {
        reconnect();
        return;
      }
      const ws = socket;
      const retired = () => inactive() || ws !== socket;
      ws.onopen = () => {
        if (retired()) return;
        backoff = 1000;
        connected = true;
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);
        void refresh(false);
      };
      ws.onmessage = (frame) => {
        if (retired()) return;
        let parsed: unknown;
        try { parsed = JSON.parse(String(frame.data)); } catch { return; }
        const event = decodeWsEvent(parsed);
        if (!event) return;
        publishWs(scopeId, event);
        if (!retired()) handlers.current.receive(event);
      };
      ws.onclose = () => {
        if (retired()) return;
        socket = undefined;
        connected = false;
        setOnline(false);
        setReconnecting(true);
        void api.healthz().then(async () => {
          if (inactive() || connected) return;
          if (isTauriEnv()) {
            setAuthSyncing(true);
            await initDaemonUrls();
          }
        }).catch(() => {
          if (!inactive() && !connected) setAuthSyncing(false);
        });
        reconnect();
      };
      ws.onerror = () => ws.close();
    }

    let stopPolling: (() => void) | undefined;
    void initDaemonUrls().catch(() => {
      if (!inactive()) setReconnecting(true);
    }).then(() => {
      if (inactive()) return;
      if (!isTauriEnv()) {
        setWebUnlockReady(true);
        if (!getAuthToken()) return;
      }
      void refresh(true);
      void connect();
      let lastPoll = Date.now();
      stopPolling = startSerialPoll(async () => {
        if (inactive() || document.hidden || handlers.current.sleeping) return;
        if (connected && Date.now() - lastPoll < 60000) return;
        lastPoll = Date.now();
        await refresh(false);
      }, () => 15000);
    });
    return () => {
      disposed = true;
      stopPolling?.();
      if (reconnectTimer !== undefined) clearTimeout(reconnectTimer);
      socket?.close();
      if (scopeId !== getScopeId()) toast.dismiss();
    };
  }, [scopeId]);
}
