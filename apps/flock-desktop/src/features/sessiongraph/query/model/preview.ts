import type {
  SessionGraphEventResponse, SessionGraphQueryRequest, SessionGraphSessionEntry,
  SessionGraphSessionResponse,
} from "../../../../types";
import { integer, record, type ResultRow } from "./results";

export function windowRequest(
  row: ResultRow, foldTools: boolean, previous?: SessionGraphSessionResponse,
): SessionGraphQueryRequest {
  const bounds = previous?.nextSeq != null
    ? { start_seq: previous.nextSeq, end_seq: previous.window.endSeq ?? undefined }
    : { around_seq: Math.floor((row.startSeq + row.endSeq) / 2), window_turns: 4 };
  return {
    operation: "session", node: row.node!, session_id: row.item.sessionId,
    ...bounds, fold_tools: foldTools, max_chars: 10000,
  };
}

function matchesTarget(row: ResultRow, value: unknown): value is Record<string, unknown> {
  if (!record(value) || !record(value.session) || value.session.sessionId !== row.item.sessionId
    || value.session.source !== row.item.source) return false;
  // A local-only read may carry no federation tags. If a canonical ID was
  // supplied on both sides, a matching alias must never hide a mismatch.
  if (value.nodeId != null && typeof value.nodeId !== "string") return false;
  if (value.peerPrefix != null && typeof value.peerPrefix !== "string") return false;
  const id = value.nodeId?.trim();
  const prefix = value.peerPrefix?.trim();
  if (!id && !prefix) return true;
  if (id && row.item.nodeId?.trim()) return id === row.node;
  if (!id && prefix && row.item.peerPrefix?.trim()) return prefix === row.item.peerPrefix.trim();
  return id === row.node || prefix === row.node;
}

function isEntry(value: unknown): value is SessionGraphSessionEntry {
  if (!record(value)) return false;
  const tool = value.toolSummary;
  if (tool != null && (!record(tool) ||
    ![tool.toolName, tool.path, tool.status, tool.errorHint].every(field => field == null || typeof field === "string")
    || (tool.exitCode != null && !integer(tool.exitCode)))) return false;
  return integer(value.seq) && integer(value.time) && typeof value.kind === "string"
    && typeof value.text === "string" && typeof value.clipped === "boolean"
    && (value.turn == null || integer(value.turn))
    && (value.folded == null || typeof value.folded === "boolean")
    && (value.originalChars == null || integer(value.originalChars))
    && (value.eventSeq == null || integer(value.eventSeq));
}

// Session cursors address a range of sequences, never an individual row.
// Include the entire boundary group, even when siblings look identical.
// Only object reuse within this client proves an exact replay. The wire entry has
// no unique record ID: seq, eventSeq and even identical text may belong to siblings.
// A separately decoded overlap has to survive until the protocol can identify it.
function inWindow(
  entries: SessionGraphSessionEntry[], cursor: number, earlier: boolean,
  previous: readonly SessionGraphSessionEntry[],
) {
  const retained = new Set(previous);
  return entries.filter(entry =>
    (earlier ? entry.seq <= cursor : entry.seq >= cursor) && !retained.has(entry));
}

function forwardCursor(
  page: Pick<SessionGraphSessionResponse, "truncated" | "nextSeq">,
  cursor: number | undefined,
  last: number | undefined, end: number | null | undefined,
) {
  const next = page.nextSeq;
  return page.truncated && next != null && (cursor == null || next > cursor)
    && (last == null || next > last) && (end == null || next <= end) ? next : null;
}

export function isInspectorContinuationStalled(
  page: Pick<SessionGraphSessionResponse, "entries" | "truncated" | "nextSeq">,
  cursor: number,
  end: number | null | undefined,
): boolean {
  if (!page.truncated) return false;
  return forwardCursor(page, cursor, page.entries.at(-1)?.seq, end) == null;
}

export function mergeInspectorWindow(
  current: SessionGraphSessionResponse,
  page: SessionGraphSessionResponse,
  direction: "earlier" | "more",
  cursor: number,
  budget: number,
): SessionGraphSessionResponse {
  const earlier = direction === "earlier";
  if ((earlier ? current.prevSeq : current.nextSeq) !== cursor) return current;

  const batch = inWindow(page.entries, cursor, earlier, current.entries);
  const entries = earlier ? [...batch, ...current.entries] : [...current.entries, ...batch];
  const first = entries[0]?.seq;
  const last = entries.at(-1)?.seq;
  const end = current.window.boundedEndSeq ?? page.window.boundedEndSeq;
  const nextSeq = earlier ? current.nextSeq : forwardCursor(page, cursor, last, end);
  const prev = page.prevSeq;
  const prevSeq = earlier
    ? (prev != null && prev < cursor && (first == null || prev < first) ? prev : null)
    : current.prevSeq;

  return {
    ...current,
    entries,
    prevSeq,
    nextSeq,
    truncated: earlier ? current.truncated : nextSeq != null,
    usedChars: current.usedChars + page.usedChars,
    budgetChars: budget === 0 ? current.budgetChars + page.budgetChars : budget,
    window: {
      ...current.window,
      startSeq: earlier ? page.window.startSeq ?? first ?? current.window.startSeq : current.window.startSeq,
      endSeq: earlier ? current.window.endSeq : page.window.endSeq ?? last ?? current.window.endSeq,
      boundedEndSeq: end,
    },
  };
}

export function readWindow(
  row: ResultRow, request: Readonly<SessionGraphQueryRequest>, response: unknown,
  previous: SessionGraphSessionResponse | null,
): SessionGraphSessionResponse | null {
  if (!matchesTarget(row, response) || response.operation !== "session"
    || !record(response.window) || response.window.foldTools !== request.fold_tools
    || ![response.window.startSeq, response.window.endSeq, response.window.aroundSeq,
      response.window.windowTurns, response.nextSeq].every(value => value === null || integer(value))
    || !Array.isArray(response.entries) || !response.entries.every(isEntry)
    || !integer(response.usedChars) || !integer(response.budgetChars)
    || !Array.isArray(response.children) || typeof response.truncated !== "boolean") return null;

  const page = response as unknown as SessionGraphSessionResponse;
  const cursor = request.start_seq;
  const prior = cursor == null ? null : previous;
  // L3's cursor advances by sequence, not by entry. Multiple tool calls
  // legitimately share one seq, so only discard overlap with an older page.
  const entries = cursor == null ? page.entries : inWindow(page.entries, cursor, false, prior?.entries ?? []);
  const end = prior?.window.endSeq ?? page.window.endSeq;
  return {
    ...page,
    window: prior?.window ?? page.window,
    entries: prior ? [...prior.entries, ...entries] : entries,
    usedChars: (prior?.usedChars ?? 0) + page.usedChars,
    budgetChars: (prior?.budgetChars ?? 0) + page.budgetChars,
    nextSeq: forwardCursor(page, cursor, entries.at(-1)?.seq, end),
  };
}

export function readEvent(
  row: ResultRow, request: Readonly<SessionGraphQueryRequest>, response: unknown,
): SessionGraphEventResponse | null {
  if (!matchesTarget(row, response) || response.operation !== "event"
    || !record(response.event) || response.event.seq !== request.seq
    || !integer(response.event.time) || typeof response.event.type !== "string"
    || !Array.isArray(response.before) || !Array.isArray(response.after)) return null;
  return response as unknown as SessionGraphEventResponse;
}
