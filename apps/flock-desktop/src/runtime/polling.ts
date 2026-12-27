import { useEffect, useRef } from "react";

/** Wait for settlement before scheduling another tick, including on a slow backend. */
export function startSerialPoll(
  task: () => Promise<void>, interval: () => number
): () => void {
  let stopped = false;
  let timer: ReturnType<typeof setTimeout>;
  const schedule = () => {
    timer = setTimeout(async () => {
      try {
        await task();
      } catch {
        // The caller owns error state. A failed read must not stop future polls.
      } finally {
        if (!stopped) schedule();
      }
    }, interval());
  };
  schedule();
  return () => {
    stopped = true;
    clearTimeout(timer);
  };
}

/** Keep one pending flight across effect restarts; retired effects cannot publish. */
export function useSyncPoll(
  enabled: boolean,
  read: (cancelled: () => boolean) => Promise<void>
) {
  const pending = useRef(false);
  const latest = useRef(read);
  latest.current = read;
  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    const stop = startSerialPoll(async () => {
      if (pending.current) return;
      pending.current = true;
      try {
        await latest.current(() => cancelled);
      } finally {
        pending.current = false;
      }
    }, () => 450);
    return () => {
      cancelled = true;
      stop();
    };
  }, [enabled]);
}
