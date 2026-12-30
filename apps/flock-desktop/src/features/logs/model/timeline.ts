export interface TimelineEntry {
  seq: number;
  id: string;
  timestamp_ms: number;
  source: string;
  level: string;
  component: string;
  pid: number;
  message: string;
  error: string | null;
  exit_code: number | null;
  correlation: string | null;
}

export interface TimelineQuery {
  source?: string;
  level?: string;
  pid?: number;
  query?: string;
  from_ms?: number;
  to_ms?: number;
  before_ms?: number;
  before_seq?: number;
  after_seq?: number;
}

export interface TimelinePage {
  entries: TimelineEntry[];
  cursor: number;
  generation: number;
  has_more: boolean;
  oldest_diagnostic?: number;
  oldest_command?: number;
}

function merge(rows: TimelineEntry[], incoming: TimelineEntry[]) {
  if (!incoming.length) return rows;
  const byId = new Map<string, TimelineEntry>();
  for (const row of [...rows, ...incoming]) byId.set(row.source + ":" + row.id, row);
  return [...byId.values()].sort((a, b) => b.timestamp_ms - a.timestamp_ms || b.seq - a.seq);
}

// History has a time boundary independent of the live sequence watermark.
// One outstanding read per filter, with a revision barrier across clears.
export function createTimelineReader(
  read: (query: TimelineQuery) => Promise<TimelinePage>,
  notify: () => void,
) {
  const state = {
    entries: [] as TimelineEntry[], busy: false, failed: false, clearFailed: false, hasMore: false,
  };
  let revision = 0;
  let cursor: number | undefined;
  let generation: number | undefined;
  let boundary: TimelineEntry | undefined;

  function invalidate() {
    revision++;
    state.busy = false;
  }

  function reset() {
    invalidate();
    cursor = generation = undefined;
    boundary = undefined;
    state.entries = [];
    state.hasMore = false;
    notify();
  }

  async function load(older = false) {
    if (state.busy || (older && (!state.hasMore || !boundary))) return;
    const current = revision;
    state.busy = true;
    notify();
    try {
      // Bound each polling pass while continuing from the last acknowledged page.
      for (let n = 0; n < 8; n++) {
        const live = !older && cursor !== undefined;
        const page = await read(older && boundary
          ? { before_ms: boundary.timestamp_ms, before_seq: boundary.seq }
          : live ? { after_seq: cursor } : {});
        if (current !== revision) return;
        if (generation !== undefined && generation !== page.generation) {
          reset();
          return load();
        }
        state.failed = false;
        generation = page.generation;
        // Drop rows pruned by another writer, even on an idle poll.
        const retained = (entry: TimelineEntry) => entry.seq >=
          ((entry.source === "command" ? page.oldest_command : page.oldest_diagnostic) ?? 0);
        const rows = state.entries.every(retained) ? state.entries : state.entries.filter(retained);
        state.entries = merge(rows, page.entries);
        if (!older) cursor = page.cursor;
        if (!live) {
          boundary = page.entries.at(-1);
          state.hasMore = page.has_more;
        }
        if (!live || !page.has_more) break;
      }
    } catch {
      if (current === revision) state.failed = true;
    } finally {
      if (current === revision) {
        state.busy = false;
        notify();
      }
    }
  }

  async function clear(remove: () => Promise<void>) {
    invalidate();
    const current = revision;
    state.busy = true;
    state.clearFailed = false;
    notify();
    try {
      await remove();
    } catch {
      if (current === revision) state.clearFailed = true;
    }
    if (current !== revision) return;
    reset();
    await load();
  }

  return { state, reset, invalidate, refresh: () => load(), older: () => load(true), clear };
}
