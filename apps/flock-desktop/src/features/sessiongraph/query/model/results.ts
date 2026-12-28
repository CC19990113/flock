import type {
  SessionGraphHit, SessionGraphQueryRequest, SessionGraphRecallCard,
  SessionGraphPageInfo, SessionGraphRemoteError, SessionGraphTimelineSession, SessionGraphUnavailableNode,
} from "../../../../types";

export interface QuerySnapshot {
  readonly scopeId: number;
  readonly mode: "recall" | "search";
  readonly query: string;
  readonly node: string;
  readonly source?: string;
  readonly workspace?: string;
}

type ResultItem = SessionGraphRecallCard | SessionGraphHit | SessionGraphTimelineSession;

export interface ResultRow {
  readonly key: string;
  /** Null means the caller must re-query a single node before opening L3. */
  readonly node: string | null;
  readonly item: ResultItem;
  readonly startSeq: number;
  readonly endSeq: number;
}

export interface QueryResults {
  readonly hasMore: boolean;
  readonly candidateCapped: boolean;
  readonly snippetsClipped: boolean;
  readonly unavailableNodes: readonly SessionGraphUnavailableNode[];
  readonly rows: readonly ResultRow[];
  readonly total: number | null;
  readonly truncated: boolean;
  readonly nextOffset: number | null;
  readonly pageOffset: number;
  readonly pageCount: number;
  readonly degraded: boolean;
  readonly degradedReason?: string;
  readonly remoteErrors: readonly SessionGraphRemoteError[];
  /** Server estimates apply only to this page, including any overlap. */
  readonly pageBudget: { totalChars: number; estimatedTokens: number } | null;
  readonly status: QueryReadStatus;
  readonly seen: ReadonlySet<string>;
}

export type QueryReadStatus = "ok" | "cursor-stalled" | "identity-uncertain" | "clipped" | "complete";

// Only raw page identities participate in loop detection. Node retries can
// populate every row of a subsequent ALL page without advancing its offset.
export function listProgress(
  offset: number, keys: string[], total: number | null, truncated: boolean, previous?: ReadonlySet<string>,
  info: SessionGraphPageInfo = {},
) {
  const seen = new Set(previous);
  const signature = JSON.stringify(keys);
  const repeated = seen.has(signature);
  seen.add(signature);
  const received = keys.length;
  const result = (status: QueryReadStatus, nextOffset: number | null = null) => ({ status, nextOffset, seen });
  const clipped = info.candidateCapped || info.snippetsClipped;
  if (!(info.hasMore ?? truncated)) return result(clipped ? "clipped" : "complete");
  const next = info.nextOffset ?? offset + received;
  if (repeated || !received || !Number.isSafeInteger(next) || next <= offset) {
    return result("cursor-stalled");
  }
  // A clipped snippet can set truncated even when the last row has been read.
  if (info.hasMore == null && total != null && next >= total) return result("clipped");
  return result("ok", next);
}

export function mergeUnavailableNodes(
  previous: readonly SessionGraphUnavailableNode[] = [], incoming: readonly SessionGraphUnavailableNode[] = [],
  recoveredHub?: string,
): SessionGraphUnavailableNode[] {
  const byHub = new Map(previous.map(node => [node.hubId, node]));
  if (recoveredHub) byHub.delete(recoveredHub);
  for (const node of incoming ?? []) byHub.set(node.hubId, node);
  return [...byHub.values()];
}

export function mergeRemoteErrors(
  previous: readonly SessionGraphRemoteError[] = [], incoming: readonly SessionGraphRemoteError[] = [],
  recoveredHub?: string,
): SessionGraphRemoteError[] {
  const byHub = new Map(previous.map(error => [error.hubId, error]));
  if (recoveredHub) byHub.delete(recoveredHub);
  for (const error of incoming ?? []) byHub.set(error.hubId, error);
  return [...byHub.values()];
}

export function capture(input: QuerySnapshot): QuerySnapshot {
  return Object.freeze({
    scopeId: input.scopeId,
    mode: input.mode,
    query: input.query.trim(),
    node: input.node.trim() || "local",
    source: input.source?.trim() || undefined,
    workspace: input.workspace?.trim() || undefined,
  });
}

export function listRequest(snapshot: QuerySnapshot, offset: number): SessionGraphQueryRequest {
  const { mode, query, source, node, workspace } = snapshot;
  const operation = query ? mode : "timeline";
  return {
    operation, node, source, workspace, offset, limit: operation === "recall" ? 20 : 40,
    ...(query && { query }),
    ...(operation === "search" && { dedupe_by_session: true }),
  };
}

export function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function integer(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value);
}

function count(value: unknown): value is number {
  return integer(value) && value >= 0;
}

function text(value: unknown): value is string {
  return typeof value === "string" && value.trim().length > 0;
}

function isUnavailableNode(value: unknown): value is SessionGraphUnavailableNode {
  return record(value) && text(value.hubId) && typeof value.displayName === "string" && text(value.reason);
}

function isRemoteError(value: unknown): value is SessionGraphRemoteError {
  return record(value) && text(value.hubId) && typeof value.displayName === "string"
    && typeof value.error === "string";
}

export function validDiagnostics(value: unknown): value is Record<string, unknown> & {
  remoteErrors?: SessionGraphRemoteError[];
  unavailableNodes?: SessionGraphUnavailableNode[];
  degraded?: boolean;
  degradedReason?: string;
  degraded_reason?: string;
} {
  return record(value)
    && (value.remoteErrors === undefined || (Array.isArray(value.remoteErrors) && value.remoteErrors.every(isRemoteError)))
    && (value.unavailableNodes === undefined || (Array.isArray(value.unavailableNodes) && value.unavailableNodes.every(isUnavailableNode)))
    && (value.degraded === undefined || typeof value.degraded === "boolean")
    && [value.degradedReason, value.degraded_reason].every(reason => reason == null || typeof reason === "string");
}

export function isItem(item: unknown, operation: SessionGraphQueryRequest["operation"]): item is ResultItem {
  if (!record(item) || !text(item.source) || !text(item.sessionId)
    || typeof item.workspace !== "string" || (item.title != null && typeof item.title !== "string")
    || (item.nodeName != null && typeof item.nodeName !== "string")
    || (item.nodeId != null && typeof item.nodeId !== "string")
    || (item.peerPrefix != null && typeof item.peerPrefix !== "string")) return false;

  switch (operation) {
    case "recall":
      return integer(item.startSeq) && integer(item.endSeq) && item.startSeq <= item.endSeq
        && count(item.chunkIdx) && typeof item.digest === "string" && integer(item.time)
        && (item.startTurn == null || integer(item.startTurn)) && (item.endTurn == null || integer(item.endTurn))
        && Number.isFinite(item.score) && Array.isArray(item.files)
        && item.files.every(file => typeof file === "string")
        && record(item.matchSignals)
        && (item.matchSignals.bm25Rank === null || count(item.matchSignals.bm25Rank))
        && (item.matchSignals.vecScore === null || Number.isFinite(item.matchSignals.vecScore));
    case "search":
      return integer(item.seq) && integer(item.time) && text(item.kind)
        && typeof item.snippet === "string" && count(item.length);
    case "timeline":
      return integer(item.lastAt) && integer(item.createdAt) && count(item.entries) && count(item.turns);
    default:
      return false;
  }
}

function makeRow(item: ResultItem, requestedNode: string): ResultRow | null {
  // Federation tags timeline rows too. The envelope's nodeId identifies the
  // responding hub, not the owner of every row in a fan-out response.
  const fanout = requestedNode.toLowerCase() === "all";
  const tags = [item.nodeId, item.peerPrefix].map(value => value?.trim())
    .filter((tag): tag is string => !!tag && tag.toLowerCase() !== "all");
  if (!fanout && tags.length && !tags.some(tag => tag.toLowerCase() === requestedNode.toLowerCase())) {
    return null;
  }
  const node = tags[0] ?? (fanout ? null : requestedNode);
  const startSeq = "startSeq" in item ? item.startSeq : "seq" in item ? item.seq : 0;
  const endSeq = "endSeq" in item ? item.endSeq : startSeq;
  const identity = "chunkIdx" in item ? ["recall", item.chunkIdx, startSeq, endSeq]
    : "seq" in item ? ["search", item.seq, item.kind] : ["timeline"];
  // Single-node pages may mix legacy untagged items with tagged ones.
  const key = JSON.stringify([fanout ? node : requestedNode, item.source, item.sessionId, ...identity]);
  return { key, node, item, startSeq, endSeq };
}

export function readPage(
  request: Readonly<SessionGraphQueryRequest>, response: unknown, previous: QueryResults | null,
): QueryResults | null {
  const { operation, offset = 0, node } = request;
  if (!node || !record(response) || !validDiagnostics(response) || response.operation !== operation
    || typeof response.truncated !== "boolean") return null;
  const items = operation === "recall" ? response.cards
    : operation === "search" ? response.hits : response.sessions;
  const total = operation === "timeline" ? null : response.total;
  const unavailable = response.unavailableNodes === undefined ? [] : response.unavailableNodes;
  if ((response.hasMore !== undefined && typeof response.hasMore !== "boolean")
    || (response.candidateCapped !== undefined && typeof response.candidateCapped !== "boolean")
    || (response.snippetsClipped !== undefined && typeof response.snippetsClipped !== "boolean")
    || (response.nextOffset != null && !count(response.nextOffset))) return null;
  const errors = response.remoteErrors === undefined ? [] : response.remoteErrors;
  if (!Array.isArray(items) || (operation !== "timeline" && !count(total))) return null;

  let pageBudget = null;
  if (operation === "recall") {
    if (!count(response.totalChars) || !count(response.estimatedTokens)) return null;
    pageBudget = { totalChars: response.totalChars, estimatedTokens: response.estimatedTokens };
  }
  const prior = offset > 0 ? previous : null;
  const rows = [...(prior?.rows ?? [])];
  const seen = new Set(rows.map(row => row.key));
  const keys: string[] = [];
  for (const item of items) {
    if (!isItem(item, operation) || (request.source && item.source !== request.source)) return null;
    const row = makeRow(item, node);
    if (!row) return null;
    keys.push(row.key);
    if (seen.has(row.key)) continue;
    seen.add(row.key);
    rows.push(row);
  }
  const available = count(total) ? total : null;
  const candidateCapped = Boolean(prior?.candidateCapped || response.candidateCapped);
  const snippetsClipped = Boolean(prior?.snippetsClipped || response.snippetsClipped);
  const progress = listProgress(offset, keys, available, response.truncated, prior?.seen, {
    hasMore: response.hasMore,
    nextOffset: response.nextOffset, candidateCapped, snippetsClipped,
  });
  return {
    rows, total: available, pageBudget, pageOffset: offset,
    truncated: response.truncated || candidateCapped || snippetsClipped || progress.nextOffset != null,
    hasMore: progress.nextOffset != null, candidateCapped, snippetsClipped,
    unavailableNodes: mergeUnavailableNodes(prior?.unavailableNodes, unavailable),
    pageCount: items.length,
    ...progress,
    degraded: Boolean(prior?.degraded || response.degraded),
    degradedReason: response.degradedReason ?? response.degraded_reason ?? prior?.degradedReason,
    remoteErrors: mergeRemoteErrors(prior?.remoteErrors, errors),
  };
}
