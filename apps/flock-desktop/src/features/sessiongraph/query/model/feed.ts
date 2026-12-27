import type {
  SessionGraphHit, SessionGraphQueryRequest, SessionGraphRecallCard, SessionGraphRecallResponse,
  SessionGraphRemoteError, SessionGraphSearchResponse, SessionGraphTimelineResponse,
  SessionGraphTimelineSession, SessionGraphTouchedFile, SessionGraphTouchedResponse,
  SessionGraphWarnings,
} from "../../../../types";
import { listProgress, mergeRemoteErrors, type QueryReadStatus } from "./results";

export type FeedResponse = SessionGraphRecallResponse | SessionGraphSearchResponse
  | SessionGraphTouchedResponse | SessionGraphTimelineResponse;
export type FeedRequest = SessionGraphQueryRequest & { operation: FeedResponse["operation"] };
type FeedItem = SessionGraphRecallCard | SessionGraphHit | SessionGraphTouchedFile | SessionGraphTimelineSession;

export interface FeedPage {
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
  return {
    degraded: Boolean(prior?.degraded || page.degraded),
    degradedReason: page.degradedReason ?? page.degraded_reason ?? prior?.degradedReason,
    remoteErrors: mergeRemoteErrors(prior?.remoteErrors, page.remoteErrors, recoveredHub),
  };
}

export function appendRows<T extends FeedItem>(previous: T[], items: T[], retryHub?: string): T[] {
  const seen = new Set(previous.map(feedKey));
  const rows = previous.slice();
  for (const item of items) {
    const node = item.nodeId?.trim();
    const row = retryHub && (!node || node.toLowerCase() === "all") ? { ...item, nodeId: retryHub } : item;
    const key = feedKey(row);
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push(row);
  }
  return rows;
}

export function readFeedPage(
  response: FeedResponse, offset: number, prior?: FeedPage, retryHub?: string,
): FeedPage {
  const page: FeedPage = {
    cards: [], hits: [], files: [], sessions: [], total: 0, totalChars: 0, estimatedTokens: 0,
    nextOffset: null, retryOffset: null, status: "complete", seen: new Set(),
    ...prior, ...mergeWarnings(prior, response, retryHub),
  };
  let items: FeedItem[];
  let added: number;
  switch (response.operation) {
    case "recall": {
      items = response.cards;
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
      items = response.hits;
      page.hits = appendRows(page.hits, response.hits, retryHub);
      added = page.hits.length - (prior?.hits.length ?? 0);
      break;
    case "touched":
      items = response.files;
      page.files = appendRows(page.files, response.files, retryHub);
      added = page.files.length - (prior?.files.length ?? 0);
      break;
    case "timeline":
      items = response.sessions;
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
  const total = "total" in response && Number.isSafeInteger(response.total) ? response.total : null;
  page.total = total ?? offset + items.length;
  const progress = listProgress(offset, items.map(feedKey), total, response.truncated, baseline);
  return {
    ...page, ...progress,
    retryOffset: progress.status === "cursor-stalled" ? offset : null,
  };
}
