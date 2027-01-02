import type {
  SessionGraphEventResponse, SessionGraphQueryRequest, SessionGraphSessionEntry,
  SessionGraphSessionResponse,
} from "../../../../types";
import { integer, record, type QueryReadStatus, type ResultRow } from "./results";

// Current bounded windows return the first included seq as the exclusive
// before_seq cursor. Older hubs can instead return the preceding existing seq.
export function earlierBoundary(page: SessionGraphSessionResponse): number | null {
  const prev = page.prevSeq;
  if (prev == null || !integer(prev) || prev < 0) return null;
  if ("boundedEndSeq" in page.window && prev === page.entries[0]?.seq) {
    return prev > 0 ? prev : null;
  }
  return integer(prev + 1) ? prev + 1 : null;
}

export function windowRequest(
  row: ResultRow, foldTools: boolean, previous?: SessionGraphSessionResponse,
): SessionGraphQueryRequest {
  const bounds = previous?.nextSeq != null
    ? { start_seq: previous.nextSeq, end_seq: previous.window.boundedEndSeq != null &&
        previous.window.boundedEndSeq >= previous.nextSeq ? previous.window.boundedEndSeq : undefined }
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

export function readWindow(
  row: ResultRow, request: Readonly<SessionGraphQueryRequest>, response: unknown,
  previous: SessionGraphSessionResponse | null,
): SessionGraphSessionResponse | null {
  if (!matchesTarget(row, response) || response.operation !== "session"
    || !record(response.window) || response.window.foldTools !== request.fold_tools
    || ![response.window.startSeq, response.window.endSeq, response.window.aroundSeq,
      response.window.windowTurns, response.window.boundedEndSeq ?? null, response.nextSeq].every(value => value === null || integer(value))
    || !Array.isArray(response.entries) || !response.entries.every(isEntry)
    || !integer(response.usedChars) || !integer(response.budgetChars)
    || !Array.isArray(response.children) || typeof response.truncated !== "boolean") return null;

  const page = response as unknown as SessionGraphSessionResponse;
  const prior = request.start_seq == null && request.before_seq == null ? null : previous;
  return mergeWindow(page, request, prior);
}

export function windowStatus(page: SessionGraphSessionResponse): QueryReadStatus {
  if (page.inspectorContinuationError) return "cursor-stalled";
  if (page.nextSeq != null || page.prevSeq != null) return "ok";
  return page.truncated || page.entries.some(entry => entry.clipped) ? "clipped" : "complete";
}

// One event can produce several distinct entries at the same sequence number.
// Remove only matching objects at a page boundary, preserving sibling multiplicity.
function entryIdentity(entry: SessionGraphSessionEntry) {
  const tool = entry.toolSummary;
  return JSON.stringify([entry.seq, entry.eventSeq, entry.kind, entry.turn, entry.time, entry.text,
    entry.folded, entry.clipped, entry.originalChars, tool?.toolName, tool?.path, tool?.status,
    tool?.exitCode, tool?.errorHint]);
}

function withoutOverlap(previous: SessionGraphSessionEntry[], incoming: SessionGraphSessionEntry[]) {
  const counts = new Map<string, number>();
  for (const entry of previous) {
    const key = entryIdentity(entry);
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  return incoming.filter(entry => {
    const key = entryIdentity(entry);
    const n = counts.get(key) ?? 0;
    if (!n) return true;
    counts.set(key, n - 1);
    return false;
  });
}

export function mergeWindow(
  page: SessionGraphSessionResponse, request: Readonly<SessionGraphQueryRequest>,
  prior: SessionGraphSessionResponse | null,
): SessionGraphSessionResponse {
  const before = request.before_seq;
  const start = request.start_seq;
  const upwards = before != null;
  const incoming = prior ? withoutOverlap(prior.entries, page.entries) : page.entries;
  const fresh = incoming.filter(entry => upwards ? entry.seq < before : start == null || entry.seq >= start);
  const first = fresh[0]?.seq;
  const last = fresh.at(-1)?.seq;
  const prev = page.prevSeq;
  const next = page.nextSeq;
  const end = request.end_seq ?? prior?.window.boundedEndSeq ?? page.window.boundedEndSeq;
  // before_seq is exclusive. A null predecessor means we reached the beginning,
  // even if the server also clipped the other end of this page.
  const badPrev = (!prior || upwards) && prev != null &&
    (!integer(prev) || prev < 0 || first == null || prev > first ||
      (prev === first && (!("boundedEndSeq" in page.window) || first === 0)) ||
      (upwards && prev >= (prior?.prevSeq ?? before)));
  const badNext = !upwards && page.truncated && next != null &&
    (!integer(next) || next < 0 || last == null || next <= last
      || (start != null && next <= start) || (end != null && next > end));
  const error = badPrev ? "Earlier continuation cursor did not move backward safely"
    : badNext ? "Continuation cursor did not advance safely" : prior?.inspectorContinuationError;

  const entries = !prior ? fresh : upwards ? [...fresh, ...prior.entries] : [...prior.entries, ...fresh];
  const window = !prior ? page.window : upwards
    ? { ...prior.window, startSeq: first ?? prior.window.startSeq }
    : { ...prior.window, endSeq: prior.window.boundedEndSeq ?? page.window.endSeq ?? last ?? prior.window.endSeq };
  return {
    ...(prior ?? page), entries, window,
    usedChars: (prior?.usedChars ?? 0) + page.usedChars,
    budgetChars: (prior?.budgetChars ?? 0) + page.budgetChars,
    prevSeq: prior && !upwards ? prior.prevSeq : badPrev ? null : prev ?? null,
    nextSeq: upwards && prior ? prior.nextSeq : page.truncated && !badNext ? next : null,
    truncated: upwards && prior ? prior.truncated : page.truncated && !badNext,
    inspectorContinuationError: error,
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
