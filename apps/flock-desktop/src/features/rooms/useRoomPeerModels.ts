import { useEffect, useRef, useState } from "react";
import { api } from "@/api";
import type { PeerModelsResponse } from "@/types";

const RETRY_DELAY_MS = 30_000;

export function useRoomPeerModels(
  canInteract: boolean,
  members: readonly string[] | undefined,
  peers: readonly { id: string }[],
) {
  const [peerModelsById, setPeerModelsById] = useState<Record<string, PeerModelsResponse | undefined>>({});
  const [modelsLoading, setModelsLoading] = useState(false);
  const retryAtRef = useRef(new Map<string, number>());
  const requestedModelsRef = useRef<Set<string>>(new Set());
  const inFlightModelsRef = useRef<Set<string>>(new Set());
  const unmountedRef = useRef(false);

  // Track component unmount (StrictMode-safe) so async peer model loads never update unmounted state
  // or get aborted mid-flight by unrelated peer/member updates.
  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
    };
  }, []);

  // Load real discovered models from each local peer in the active room (or peer roster).
  useEffect(() => {
    if (!canInteract) return;
    const targetIds = new Set<string>();
    for (const member of members ?? []) {
      const id = member.trim();
      if (id && id.toLowerCase() !== "human") targetIds.add(id);
    }
    for (const peer of peers) {
      if (peer.id && peer.id.toLowerCase() !== "human") targetIds.add(peer.id);
    }
    // Changing rooms must not immediately retry every unreachable peer.
    const now = Date.now();
    for (const [id, retryAt] of retryAtRef.current) {
      if (retryAt <= now) retryAtRef.current.delete(id);
    }
    const missing = [...targetIds].filter(
      (id) => !requestedModelsRef.current.has(id) && !retryAtRef.current.has(id),
    );
    if (missing.length === 0) {
      if (inFlightModelsRef.current.size === 0) {
        setModelsLoading(false);
      }
      return;
    }

    for (const id of missing) {
      requestedModelsRef.current.add(id);
      inFlightModelsRef.current.add(id);
    }
    setModelsLoading(true);

    for (const peerId of missing) {
      void api
        .getPeerModels(peerId)
        .then((resp) => {
          if (unmountedRef.current || !resp) return;
          setPeerModelsById((prev) => ({ ...prev, [peerId]: resp }));
        })
        .catch(() => {
          retryAtRef.current.set(peerId, Date.now() + RETRY_DELAY_MS);
          requestedModelsRef.current.delete(peerId);
        })
        .finally(() => {
          inFlightModelsRef.current.delete(peerId);
          if (!unmountedRef.current && inFlightModelsRef.current.size === 0) {
            setModelsLoading(false);
          }
        });
    }
  }, [canInteract, members, peers]);

  return { peerModelsById, modelsLoading };
}
