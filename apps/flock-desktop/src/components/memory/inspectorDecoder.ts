import { integer, isItem, record } from "../../features/sessiongraph/query/model/results";
import type {
  SessionGraphEventResponse, SessionGraphRawEvent, SessionGraphSessionResponse,
  SessionGraphTimelineSession,
} from "../../types";
import type { SelectedTarget } from "./memoryUtils";

type Decoded<T> = { ok: true; data: T } | { ok: false; error: string; retryable: true };
type Target = Pick<SelectedTarget, "sessionId" | "node"> & { source?: string };
type Tagged = {
  session: SessionGraphTimelineSession;
  nodeId?: string;
  node?: string;
  peerPrefix?: string;
};

function failure(error: string) {
  return { ok: false, error, retryable: true } as const;
}

function count(value: unknown): value is number {
  return integer(value) && value >= 0;
}

function text(value: unknown): value is string {
  return typeof value === "string" && value.trim().length > 0;
}

function optionalString(value: unknown) {
  return value == null || typeof value === "string";
}

function isTagged(value: unknown): value is Tagged & Record<string, unknown> {
  if (!record(value) || !record(value.session)) return false;
  const s = value.session;
  return text(s.sessionId) && text(s.source) && typeof s.workspace === "string"
    && integer(s.createdAt) && integer(s.lastAt) && count(s.entries) && count(s.turns)
    && [s.title, s.origin, s.parentSession, s.agentPreset, value.nodeId, value.nodeName,
      value.peerPrefix, value.node].every(optionalString);
}

function matchesTarget(value: Tagged, selected: Target): boolean {
  if (value.session.sessionId !== selected.sessionId
    || (selected.source !== undefined && value.session.source !== selected.source)) {
    return false;
  }
  // resolveTargetNode prefers the canonical ID. Never let a prefix mask a different ID.
  const node = value.nodeId?.trim() || value.node?.trim() || value.peerPrefix?.trim() || "local";
  return node === (selected.node?.trim() || "local");
}

export function isInspectorAnchorMismatch(
  data: SessionGraphSessionResponse | null,
  selected: SelectedTarget,
  loading = false,
): boolean {
  // The L3 request's anchor is aroundSeq, not the first entry of a paged window.
  return loading || !data || !matchesTarget(data, selected)
    || data.window.aroundSeq !== selected.aroundSeq;
}

function isEntry(value: unknown): boolean {
  if (!record(value)) return false;
  const tool = value.toolSummary;
  if (tool != null && (!record(tool)
    || ![tool.toolName, tool.path, tool.status, tool.errorHint].every(optionalString)
    || (tool.exitCode != null && !integer(tool.exitCode)))) return false;
  return count(value.seq) && integer(value.time) && text(value.kind)
    && typeof value.text === "string" && typeof value.clipped === "boolean"
    && (value.turn == null || integer(value.turn))
    && (value.folded == null || typeof value.folded === "boolean")
    && (value.originalChars == null || count(value.originalChars))
    && (value.eventSeq == null || count(value.eventSeq));
}

export function decodeInspectorSessionResponse(
  value: unknown, selected?: Target,
): Decoded<SessionGraphSessionResponse> {
  if (!isTagged(value) || (value.operation !== undefined && value.operation !== "session")) {
    return failure("Invalid session response");
  }
  if (selected && !matchesTarget(value, selected)) return failure("Session target mismatch");
  const w = value.window;
  if (!record(w) || typeof w.foldTools !== "boolean"
    || ![w.startSeq, w.endSeq, w.aroundSeq, w.windowTurns].every(n => n === null || count(n))
    || (w.boundedEndSeq != null && !count(w.boundedEndSeq))
    || (count(w.startSeq) && count(w.endSeq) && w.startSeq > w.endSeq)) {
    return failure("Invalid session window");
  }
  if (!Array.isArray(value.entries) || !value.entries.every(isEntry)
    || !Array.isArray(value.children) || !value.children.every(id => typeof id === "string")) {
    return failure("Invalid session entries");
  }
  if (!count(value.budgetChars) || !count(value.usedChars) || typeof value.truncated !== "boolean"
    || (value.prevSeq != null && !count(value.prevSeq))
    || (value.nextSeq !== null && !count(value.nextSeq))) {
    return failure("Invalid session pagination or budget");
  }
  return { ok: true, data: { ...value, operation: "session" } as SessionGraphSessionResponse };
}

function isRawEvent(value: unknown): value is SessionGraphRawEvent {
  return record(value) && count(value.seq) && integer(value.time) && text(value.type);
}

// The legacy inspector stores only response.event. Check the requested seq even there.
export function decodeInspectorEvent(
  value: unknown, expectedSeq?: number,
): Decoded<SessionGraphRawEvent> {
  if (!isRawEvent(value)) return failure("Missing or invalid raw event");
  if (expectedSeq != null && value.seq !== expectedSeq) return failure("Raw event sequence mismatch");
  return { ok: true, data: value };
}

export function decodeInspectorEventResponse(
  value: unknown, selected?: Target, expectedSeq?: number,
): Decoded<SessionGraphEventResponse> {
  if (!isTagged(value) || (value.operation !== undefined && value.operation !== "event")
    || !Array.isArray(value.before) || !value.before.every(isRawEvent)
    || !Array.isArray(value.after) || !value.after.every(isRawEvent)) {
    return failure("Invalid event response");
  }
  if (selected && !matchesTarget(value, selected)) return failure("Event target mismatch");
  const event = decodeInspectorEvent(value.event, expectedSeq);
  if (!event.ok) return event;
  return { ok: true, data: { ...value, operation: "event", event: event.data } as SessionGraphEventResponse };
}

export function safeJsonStringify(value: unknown): Decoded<string> {
  try {
    // Bound indentation before deep inputs can exhaust the stack or allocate huge strings.
    const stack: object[] = [];
    const json = JSON.stringify(value, function (_key, item) {
      if (item && typeof item === "object") {
        while (stack.length && stack.at(-1) !== this) stack.pop();
        if (stack.length >= 80) throw new RangeError();
        stack.push(item);
      }
      return item;
    }, 2);
    if (typeof json === "string") return { ok: true, data: json };
  } catch {
    // Do not echo arbitrary payloads or exception details into the error UI.
  }
  return failure("Cannot serialize raw event as JSON (circular, too deep or unsupported)");
}

export const RAW_PREVIEW_CHARS = 12_000;

export function previewRawEvent(event: SessionGraphRawEvent, limit = RAW_PREVIEW_CHARS) {
  const payload = event.data !== undefined ? event.data : event.record !== undefined ? event.record : event;
  const result = typeof payload === "string" ? { ok: true, data: payload } as const : safeJsonStringify(payload);
  if (!result.ok) return result;
  const full = result.data;
  let end = count(limit) ? limit : RAW_PREVIEW_CHARS;
  // Avoid splitting a surrogate pair at the display boundary.
  if (end < full.length && /[\uD800-\uDBFF]/.test(full.charAt(end - 1))) end--;
  return {
    ok: true, full, preview: full.slice(0, end), totalChars: full.length, truncated: full.length > end,
  } as const;
}

export function validTrace(value: unknown): boolean {
  // Bound recursion before either the counter or the tree renderer traverses it.
  function validNodes(nodes: unknown, depth: number): boolean {
    return nodes == null || (Array.isArray(nodes) && nodes.every(node =>
      depth <= 16 && record(node) && isItem(node.session, "timeline") &&
      validNodes(node.descendants, depth + 1)));
  }
  return record(value) && value.operation === "trace" &&
    (value.ancestors == null || (Array.isArray(value.ancestors) &&
      value.ancestors.every(item => isItem(item, "timeline")))) && validNodes(value.descendants, 1);
}

export function validWorkspaces(rows: unknown): boolean {
  return Array.isArray(rows) && rows.every(row => record(row) &&
    typeof row.workspace === "string" && count(row.sessions) && integer(row.lastAt));
}

export function validSourceStats(rows: unknown): boolean {
  return rows == null || (Array.isArray(rows) && rows.every(row => record(row) &&
    text(row.source) && count(row.sessions) && (row.digests == null || count(row.digests))));
}
