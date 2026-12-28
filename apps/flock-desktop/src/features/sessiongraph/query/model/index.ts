import type {
  SessionGraphEventResponse, SessionGraphQueryRequest, SessionGraphSessionResponse,
} from "../../../../types";
import { earlierBoundary, readEvent, readWindow, windowRequest, windowStatus } from "./preview";
import {
  capture, listRequest, readPage, type QueryReadStatus, type QueryResults, type QuerySnapshot, type ResultRow,
} from "./results";

export type { QueryResults, QuerySnapshot, ResultRow } from "./results";
export type { QueryReadStatus } from "./results";

export interface QueryTicket {
  readonly scopeId: number;
  readonly generation: number;
  readonly request: Readonly<SessionGraphQueryRequest>;
}

export interface QueryError {
  readonly code: "failed" | "invalidResponse" | "requery";
  readonly message?: string;
  readonly continuation?: boolean;
  readonly direction?: "earlierPreview" | "morePreview";
}

interface ReadState<T> {
  readonly pending: QueryTicket | null;
  /** A failed refresh keeps the last success for this resource alongside error. */
  readonly data: T | null;
  readonly error: QueryError | null;
  readonly status: QueryReadStatus;
}

interface Preview extends ReadState<SessionGraphSessionResponse> {
  readonly row: ResultRow;
  readonly foldTools: boolean;
  readonly event: (ReadState<SessionGraphEventResponse> & { readonly seq: number }) | null;
}

export interface QueryState {
  readonly generation: number;
  readonly snapshot: QuerySnapshot | null;
  readonly list: ReadState<QueryResults>;
  readonly preview: Preview | null;
}

type Completion =
  | { type: "resolve"; ticket: QueryTicket; response: unknown }
  | { type: "reject"; ticket: QueryTicket; message: string };

export type QueryAction =
  | { type: "submit"; snapshot: QuerySnapshot }
  | { type: "reset" }
  | { type: "nextPage" }
  | { type: "openPreview"; key: string; foldTools?: boolean }
  | { type: "closePreview" }
  | { type: "morePreview" }
  | { type: "earlierPreview" }
  | { type: "openEvent"; seq: number }
  | { type: "closeEvent" }
  | Completion;

const empty = { pending: null, data: null, error: null, status: "complete" as const };
const initial: QueryState = { generation: 0, snapshot: null, list: empty, preview: null };

function start(
  scopeId: number, generation: number, request: SessionGraphQueryRequest,
): QueryTicket {
  return Object.freeze({ scopeId, generation, request: Object.freeze(request) });
}

function finish<T>(
  read: ReadState<T>, action: Completion, decode: (response: unknown) => T | null,
  statusOf: (value: T) => QueryReadStatus = () => "complete",
): ReadState<T> {
  const request = read.pending?.request;
  const continuation = Boolean(request?.offset || request?.start_seq != null || request?.before_seq != null);
  const data = action.type === "resolve" ? decode(action.response) : null;
  if (data !== null) return { pending: null, data, error: null, status: statusOf(data) };
  // A transport failure leaves the last valid cursor available for retry.
  const error: QueryError = action.type === "reject"
    ? { code: "failed", message: action.message, continuation }
    : { code: "invalidResponse", continuation };
  return { pending: null, data: read.data, error, status: read.data ? statusOf(read.data) : "complete" };
}

function complete(state: QueryState, action: Completion): QueryState {
  const { list, preview } = state;
  const { generation, scopeId } = action.ticket;
  if (scopeId !== state.snapshot?.scopeId) return state;
  const page = list.pending;
  if (page?.generation === generation) {
    return {
      ...state,
      list: finish(list, action, response => readPage(page.request, response, list.data), data => data.status),
    };
  }
  if (!preview) return state;
  const window = preview.pending;
  if (window?.generation === generation) {
    const read = finish(preview, action, response =>
      readWindow(preview.row, window.request, response, preview.data), windowStatus);
    const direction = window.request.before_seq != null ? "earlierPreview"
      : window.request.start_seq != null ? "morePreview" : undefined;
    // A bad cursor must leave the last committed window available for replay.
    if (read.status === "cursor-stalled" && !read.error) {
      return { ...state, preview: { ...preview, ...read, data: direction ? preview.data : read.data,
        error: { code: "invalidResponse", direction, continuation: !!direction } } };
    }
    return { ...state, preview: { ...preview, ...read,
      error: read.error && direction ? { ...read.error, direction } : read.error } };
  }
  const event = preview.event;
  const raw = event?.pending;
  if (event && raw?.generation === generation) {
    const read = finish(event, action, response => readEvent(preview.row, raw.request, response));
    return { ...state, preview: { ...preview, event: { ...event, ...read } } };
  }
  return state;
}

/**
 * Submit a draft to capture it. Dispatch reset when abandoning the query or
 * changing scope. The caller runs each new pending ticket once and returns it
 * unchanged with resolve/reject. Raw preview data must never enter viewState.
 */
export function reduceQuery(state: QueryState = initial, action: QueryAction): QueryState {
  const { snapshot, list, preview } = state;
  const generation = state.generation + 1;
  switch (action.type) {
    case "reset":
      return { ...initial, generation };
    case "submit": {
      const next = capture(action.snapshot);
      const pending = start(next.scopeId, generation, listRequest(next, 0));
      const same = snapshot && snapshot.scopeId === next.scopeId && snapshot.mode === next.mode
        && snapshot.query === next.query && snapshot.node === next.node
        && snapshot.workspace === next.workspace && snapshot.source === next.source;
      return {
        generation, snapshot: next, preview: null,
        list: { pending, data: same ? list.data : null, error: null, status: "ok" },
      };
    }
    case "nextPage": {
      const offset = list.data?.status === "cursor-stalled" ? list.data.pageOffset : list.data?.nextOffset;
      if (!snapshot || list.pending || offset == null) return state;
      const pending = start(snapshot.scopeId, generation, listRequest(snapshot, offset));
      return { ...state, generation, list: { ...list, pending, error: null, status: "ok" } };
    }
    case "openPreview": {
      if (!snapshot || list.pending?.request.offset === 0) return state;
      const row = list.data?.rows.find(candidate => candidate.key === action.key);
      if (!row) return state;
      const foldTools = action.foldTools ?? true;
      const same = preview?.row.key === row.key && preview.foldTools === foldTools;
      return {
        ...state, generation,
        preview: {
          row, foldTools, event: null, data: same ? preview.data : null,
          pending: row.node ? start(snapshot.scopeId, generation, windowRequest(row, foldTools)) : null,
          error: row.node ? null : { code: "requery" },
          status: row.node ? "ok" : "complete",
        },
      };
    }
    case "closePreview":
      return preview ? { ...state, preview: null } : state;
    case "earlierPreview":
    case "morePreview": {
      if (!snapshot || !preview?.row.node || preview.pending || !preview.data) return state;
      const earlier = action.type === "earlierPreview";
      const cursor = earlier ? earlierBoundary(preview.data) : preview.data.nextSeq;
      if (cursor == null) return state;
      const request: SessionGraphQueryRequest = earlier ? {
        operation: "session", node: preview.row.node, session_id: preview.row.item.sessionId,
        before_seq: cursor, fold_tools: preview.foldTools, max_chars: 10000,
      } : windowRequest(preview.row, preview.foldTools, preview.data);
      const pending = start(snapshot.scopeId, generation, request);
      return { ...state, generation, preview: { ...preview, pending, error: null, status: "ok" } };
    }
    case "openEvent": {
      const { seq } = action;
      if (!snapshot || !preview?.row.node || (preview.pending && preview.pending.request.start_seq == null && preview.pending.request.before_seq == null)
        || !preview.data?.entries.some(entry =>
        entry.folded && (entry.eventSeq ?? entry.seq) === seq)) return state;
      const pending = start(snapshot.scopeId, generation, {
        operation: "event", node: preview.row.node, session_id: preview.row.item.sessionId, seq,
      });
      const data = preview.event?.seq === seq ? preview.event.data : null;
      return { ...state, generation, preview: { ...preview, event: { seq, pending, data, error: null, status: "ok" } } };
    }
    case "closeEvent":
      return preview?.event ? { ...state, preview: { ...preview, event: null } } : state;
    case "resolve":
    case "reject":
      return complete(state, action);
  }
}
