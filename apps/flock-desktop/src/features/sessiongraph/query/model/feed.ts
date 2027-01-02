import type {
  SessionGraphHit, SessionGraphQueryRequest, SessionGraphRecallCard, SessionGraphRecallResponse,
  SessionGraphRemoteError, SessionGraphSearchResponse, SessionGraphTimelineResponse,
  SessionGraphTimelineSession, SessionGraphTouchedFile, SessionGraphTouchedResponse,
  SessionGraphWarnings, SessionGraphUnavailableNode,
} from "../../../../types";
import { isItem, record, listProgress, mergeRemoteErrors, mergeUnavailableNodes, validDiagnostics, type QueryReadStatus } from "./results";

export type FeedResponse = SessionGraphRecallResponse | SessionGraphSearchResponse
  | SessionGraphTouchedResponse | SessionGraphTimelineResponse;
export type FeedRequest = SessionGraphQueryRequest & { operation: FeedResponse["operation"] };
type FeedItem = SessionGraphRecallCard | SessionGraphHit | SessionGraphTouchedFile | SessionGraphTimelineSession;

export interface FeedPage {
  retrieval?: SessionGraphSearchResponse["retrieval"];
  cards: SessionGraphRecallCard[];
  hits: SessionGraphHit[];
  files: SessionGraphTouchedFile[];
  sessions: SessionGraphTimelineSession[];
  total: number;
  totalChars: number;
  estimatedTokens: number;
  vectorUsed?: boolean;
  vectorCount?: number;
  vectorStatus?: string;
  degradedReason?: string;
  degraded: boolean;
  remoteErrors: SessionGraphRemoteError[];
  unavailableNodes: SessionGraphUnavailableNode[];
  hasMore: boolean;
  candidateCapped: boolean;
  snippetsClipped: boolean;
  status: QueryReadStatus;
  nextOffset: number | null;
  retryOffset: number | null;
  /** Only raw page identities participate in loop detection. */
  seen: ReadonlySet<string>;
}

export function feedKey(item: FeedItem): string {
  const node = [item.nodeId, item.peerPrefix].map(tag => tag?.trim())
    .find(tag => tag && tag.toLowerCase() !== "all") ?? "local";
  if ("path" in item) return JSON.stringify(["file", node, item.path]);
  const identity = "chunkIdx" in item ? ["recall", item.chunkIdx, item.startSeq, item.endSeq]
    : "seq" in item ? ["hit", item.seq, item.kind] : ["recent"];
  return JSON.stringify([node, item.source, item.sessionId, ...identity]);
}

export function mergeWarnings(
  prior: SessionGraphWarnings | undefined, page: SessionGraphWarnings, recoveredHub?: string,
) {
  const remoteErrors = mergeRemoteErrors(prior?.remoteErrors, page.remoteErrors, recoveredHub);
  const unavailableNodes = mergeUnavailableNodes(prior?.unavailableNodes, page.unavailableNodes, recoveredHub);
  const priorReason = prior?.degradedReason ?? prior?.degraded_reason;
  const recovered = recoveredHub && prior?.remoteErrors?.some(error => error.hubId === recoveredHub)
    && !remoteErrors.length && !unavailableNodes.length && !priorReason;
  return {
    remoteErrors, unavailableNodes,
    degraded: Boolean((prior?.degraded && !recovered) || page.degraded),
    degradedReason: page.degradedReason ?? page.degraded_reason ?? priorReason,
  };
}

export function appendRows<T extends FeedItem>(previous: T[], items: T[], retryHub?: string): T[] {
  const seen = new Set(previous.map(feedKey));
  const rows = previous.slice();
  for (const item of items) {
    const node = item.nodeId?.trim();
    if (retryHub && node && node !== retryHub) throw new Error("Unexpected retry node");
    const row = retryHub && !node ? { ...item, nodeId: retryHub } : item;
    const key = feedKey(row);
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push(row);
  }
  return rows;
}

export function validFile(file: unknown): file is SessionGraphTouchedFile {
  const strings = (value: unknown) => Array.isArray(value) && value.every(entry => typeof entry === "string");
  return record(file) && typeof file.path === "string" && strings(file.tools) && strings(file.sessionIds)
    && Number.isSafeInteger(file.count) && Number.isSafeInteger(file.lastAt)
    && [file.nodeId, file.nodeName, file.peerPrefix].every(tag => tag == null || typeof tag === "string");
}

export function readFeedPage(
  response: FeedResponse, offset: number, prior?: FeedPage, retryHub?: string,
): FeedPage {
  if (!validDiagnostics(response)) throw new Error("Invalid memory diagnostics");
  const page: FeedPage = {
    cards: [], hits: [], files: [], sessions: [], total: 0, totalChars: 0, estimatedTokens: 0,
    nextOffset: null, retryOffset: null, status: "complete", seen: new Set(),
    hasMore: false, candidateCapped: false, snippetsClipped: false,
    ...prior, ...mergeWarnings(prior, response, retryHub),
  };
  if ((response.operation === "recall" || response.operation === "search") && response.retrieval) {
    page.retrieval = response.retrieval;
  }
  const incoming = response.operation === "recall" ? response.cards
    : response.operation === "search" ? response.hits
    : response.operation === "timeline" ? response.sessions : response.files;
  // Do not commit a page that cannot be identified and replayed reliably.
  if (!Array.isArray(incoming)) throw new Error("Invalid memory response");
  if (incoming.some(row => !record(row) || ("path" in row
    ? typeof row.path !== "string" || !row.path.trim()
    : typeof row.sessionId !== "string" || !row.sessionId.trim() ||
      typeof row.source !== "string" || !row.source.trim()))) {
    if (retryHub) throw new Error("Missing result identity");
    return { ...page, status: "identity-uncertain", nextOffset: null, retryOffset: offset, hasMore: false };
  }
  if (!incoming.every(row => response.operation === "touched" ? validFile(row) : isItem(row, response.operation))) {
    throw new Error("Invalid memory response");
  }
  page.candidateCapped ||= !!response.candidateCapped;
  page.snippetsClipped ||= !!response.snippetsClipped;
  let added: number;
  switch (response.operation) {
    case "recall": {
      page.cards = appendRows(page.cards, response.cards, retryHub);
      added = page.cards.length - (prior?.cards.length ?? 0);
      // Ranking evidence belongs to this response, even on a stalled page.
      page.vectorUsed = response.vectorUsed ?? response.vector_used;
      page.vectorCount = response.vectorCount ?? response.vector_count;
      page.vectorStatus = response.vectorStatus ?? response.vector_status;
      if (added || !prior) {
        page.totalChars += response.totalChars ?? 0;
        page.estimatedTokens += response.estimatedTokens ?? 0;
      }
      break;
    }
    case "search":
      page.hits = appendRows(page.hits, response.hits, retryHub);
      added = page.hits.length - (prior?.hits.length ?? 0);
      break;
    case "touched":
      page.files = appendRows(page.files, response.files, retryHub);
      added = page.files.length - (prior?.files.length ?? 0);
      break;
    case "timeline":
      page.sessions = appendRows(page.sessions, response.sessions, retryHub);
      added = page.sessions.length - (prior?.sessions.length ?? 0);
      break;
    default:
      throw new Error("Invalid memory response");
  }

  // A single-node retry enriches ALL results without moving the ALL cursor.
  if (retryHub) {
    page.total += added;
    return page;
  }
  // Replay a stalled offset against a fresh baseline, retaining committed rows.
  const baseline = prior?.retryOffset === offset ? undefined : prior?.seen;
  const total = typeof response.total === "number" && Number.isSafeInteger(response.total) && response.total >= 0
    ? response.total : null;
  page.total = total ?? offset + incoming.length;
  const progress = listProgress(offset, incoming.map(feedKey), total, response.truncated, baseline, {
    hasMore: response.hasMore, nextOffset: response.nextOffset,
    candidateCapped: page.candidateCapped, snippetsClipped: page.snippetsClipped,
  });
  return {
    ...page, ...progress, hasMore: progress.nextOffset != null,
    retryOffset: progress.status === "cursor-stalled" ? offset : null,
  };
}
