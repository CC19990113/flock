import { useLayoutEffect, useRef, useState } from "react";
import type { SessionGraphProgressPayload } from "../../../../types";

interface Entry { seq: number; text: string }

// Hub snapshots carry a sliding tail. Append only the non-overlapping suffix.
export function appendFeed(previous: Entry[], incoming: string[]) {
  let overlap = Math.min(previous.length, incoming.length);
  while (overlap > 0 && !previous.slice(-overlap).every((row, i) => row.text === incoming[i])) {
    overlap--;
  }
  if (overlap === incoming.length) return previous;
  const last = previous.at(-1)?.seq ?? 0;
  return [...previous, ...incoming.slice(overlap).map((text, i) => ({ seq: last + i + 1, text }))].slice(-60);
}

export function useFeed(progress: SessionGraphProgressPayload | null) {
  const [entries, setEntries] = useState<Entry[]>([]);
  const [reading, setReading] = useState<Entry[] | null>(null);
  const run = useRef<string | undefined>(undefined);
  const body = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const changed = run.current !== progress?.run_id;
    run.current = progress?.run_id;
    if (changed) setReading(null);
    setEntries(previous => appendFeed(changed ? [] : previous, progress?.recent_items ?? []));
  }, [progress?.run_id, progress?.recent_items]);

  useLayoutEffect(() => {
    if (!reading && body.current) body.current.scrollTop = body.current.scrollHeight;
  }, [entries, reading]);

  function onScroll() {
    const el = body.current;
    if (!el) return;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight <= 12;
    setReading(atEnd ? null : reading ?? entries);
  }

  return { body, entries: reading ?? entries, onScroll, paused: !!reading, follow: () => setReading(null) };
}
